//! Optional parallel wake path. No microphone, cloud or ASR access in the worker.
use super::{Detector, RATE, WAKE};
use crate::{config::Config, speaker::Verifier};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

const WINDOW: usize = 13 * 256 * 8 - 1536;
const STRIDE: usize = RATE * 195 / 1000;
const MAX_AGE: usize = RATE * 4 / 10;

struct Frame {
    end: usize,
    queued: Instant,
    pcm: Vec<i16>,
}

enum Reply {
    Ready,
    Hit(usize, Instant),
}

pub(super) struct Rescue {
    tx: SyncSender<Frame>,
    rx: Receiver<Reply>,
    pub ready: bool,
    pub failed: bool,
    tail: VecDeque<i16>,
    total: usize,
    last: usize,
}

impl Rescue {
    pub fn new() -> Self {
        // Rendezvous only. Never queue additional audio behind slow inference.
        let (tx, input) = mpsc::sync_channel(0);
        let (output, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = worker(input, output);
        });
        Self {
            tx,
            rx,
            ready: false,
            failed: false,
            tail: VecDeque::with_capacity(WINDOW),
            total: 0,
            last: 0,
        }
    }

    // Invalidate both pending worker replies and the previous phrase's audio.
    pub fn reset(&mut self) {
        self.tail.clear();
        self.total += MAX_AGE + 1;
        self.last = self.total;
    }

    pub fn feed(&mut self, pcm: &[i16]) -> Option<Vec<i16>> {
        if self.failed {
            return None;
        }
        self.total += pcm.len();
        self.tail.extend(pcm);
        self.tail.drain(..self.tail.len().saturating_sub(WINDOW));
        loop {
            match self.rx.try_recv() {
                Ok(Reply::Ready) => self.ready = true,
                Ok(Reply::Hit(end, queued)) => {
                    let age = self.total.saturating_sub(end);
                    if age <= MAX_AGE && queued.elapsed() <= Duration::from_millis(400) {
                        // Keep the same 160 ms pre-roll plus speech during inference.
                        let start = self.tail.len().saturating_sub(age + 2560);
                        return Some(self.tail.range(start..).copied().collect());
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed = true;
                    return None;
                }
            }
        }
        if self.ready
            && self.total - self.last >= STRIDE
            && self.tail.len() >= RATE
            && self
                .tail
                .iter()
                .rev()
                .take(STRIDE * 2)
                .any(|s| s.unsigned_abs() > 96)
        {
            let mut samples = vec![0; WINDOW - self.tail.len()];
            samples.extend(&self.tail);
            if self
                .tx
                .try_send(Frame {
                    end: self.total,
                    queued: Instant::now(),
                    pcm: samples,
                })
                .is_ok()
            {
                self.last = self.total;
            }
        }
        None
    }
}

// Verify the same separated track that produced the keyword. A different
// speaker saying the word over the owner's ordinary speech must not qualify.
fn matched(detector: &mut Detector, track: &[i16]) -> bool {
    if track.iter().all(|v| *v == 0) {
        return false;
    }
    detector.stream = detector.model.create_stream();
    detector.tail.clear();
    detector.peak = 0.;
    detector.verifier.as_mut().unwrap().clear();
    let mut padded = track.to_vec();
    padded.resize(WINDOW + 3200, 0);
    for (i, chunk) in padded.chunks(1040).enumerate() {
        if let Some((word, _)) = detector.feed(chunk) {
            return word == WAKE && (i + 1) * 1040 + 4800 >= WINDOW;
        }
    }
    false
}

fn worker(input: Receiver<Frame>, output: mpsc::Sender<Reply>) -> io::Result<()> {
    let root = Config::config_dir().join("speaker");
    let mut detector = Detector::load(false).map_err(io::Error::other)?;
    detector.verifier = Some(Verifier::load().map_err(io::Error::other)?);
    let mut child = Command::new(root.join("separation/bin/python"))
        .args([
            "-I",
            "-c",
            concat!(include_str!("../mossformer_mlx.py"), "\nserve(sys.argv[1])"),
        ])
        .arg(root.join("mossformer.onnx"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| {
        let mut writer = child.stdin.take().unwrap();
        let mut reader = child.stdout.take().unwrap();
        let mut hello = [0; 2];
        reader.read_exact(&mut hello)?;
        if &hello != b"OK" || output.send(Reply::Ready).is_err() {
            return Ok(());
        }
        let mut bytes = vec![0; WINDOW * 4];
        for frame in input {
            let raw: Vec<u8> = frame.pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
            writer.write_all(&raw)?;
            reader.read_exact(&mut bytes)?;
            for stream in bytes.chunks_exact(WINDOW * 2) {
                let track: Vec<_> = stream
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect();
                if matched(&mut detector, &track) {
                    if output.send(Reply::Hit(frame.end, frame.queued)).is_err() {
                        return Ok(());
                    }
                    break;
                }
            }
        }
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_hits_never_promote_audio() {
        let (tx, _input) = mpsc::sync_channel(0);
        let (output, rx) = mpsc::channel();
        let mut r = Rescue {
            tx,
            rx,
            ready: true,
            failed: false,
            tail: VecDeque::new(),
            total: 0,
            last: 0,
        };
        output.send(Reply::Hit(0, Instant::now())).unwrap();
        assert!(r.feed(&vec![1; MAX_AGE + 1]).is_none());
        output
            .send(Reply::Hit(r.total, Instant::now() - Duration::from_secs(1)))
            .unwrap();
        assert!(r.feed(&[1]).is_none());
        output.send(Reply::Hit(r.total, Instant::now())).unwrap();
        assert_eq!(r.feed(&[2; 520]).unwrap().len(), 2560 + 520);
        output.send(Reply::Hit(r.total, Instant::now())).unwrap();
        r.reset();
        assert!(r.feed(&[1]).is_none());
        drop(output);
        assert!(r.feed(&[0]).is_none() && r.failed);
    }

    #[test]
    #[ignore = "requires installed MLX, local profile and labelled PCM fixtures"]
    fn realtime_rescue() {
        let path = std::path::PathBuf::from(std::env::var("SPEAKY_RESCUE").unwrap());
        let mut files: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        let mut r = Rescue::new();
        let boot = Instant::now();
        while !r.ready {
            r.feed(&[]);
            assert!(!r.failed && boot.elapsed().as_secs() < 45);
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("startup {:?}", boot.elapsed());
        let mut failures = vec![];
        let mut counts = [0, 0];
        for file in files {
            let name = file.file_name().unwrap().to_string_lossy();
            let Some((expected, _)) = name.split_once('_') else {
                continue;
            };
            let millis: usize = expected.parse().unwrap();
            counts[usize::from(millis > 0)] += 1;
            let pcm: Vec<i16> = std::fs::read(&file)
                .unwrap()
                .chunks_exact(2)
                .map(|v| i16::from_le_bytes([v[0], v[1]]))
                .collect();
            let mut normal = Detector::load(false).unwrap();
            normal.strict = true;
            normal.verifier = Some(Verifier::load().unwrap());
            let mut hit = None;
            r.reset();
            let start = Instant::now();
            for (n, chunk) in pcm.chunks(1040).enumerate() {
                let target = Duration::from_millis(65 * (n as u64 + 1));
                std::thread::sleep(target.saturating_sub(start.elapsed()));
                let raw = normal.feed(chunk).is_some();
                if raw || r.feed(chunk).is_some() {
                    hit = Some((start.elapsed().as_millis() as i64 - millis as i64, raw));
                    break;
                }
            }
            println!("{name} latency_ms, direct: {hit:?}");
            if millis == 0 && hit.is_some()
                || millis > 0 && !hit.is_some_and(|(d, _)| (-250..=700).contains(&d))
            {
                failures.push(name.into_owned());
            }
        }
        assert!(
            counts.iter().all(|&n| n > 0),
            "need positive and negative fixtures"
        );
        assert!(failures.is_empty(), "{failures:?}");
    }
}

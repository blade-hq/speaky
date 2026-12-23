//! Optional parallel wake path. No microphone, cloud or ASR access in the worker.
use super::{Detector, RATE, WAKE, WAKE_CONTEXT, WAKE_STEP};
use crate::{config::Config, speaker::Verifier};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

const WINDOW: usize = 13 * 256 * 8 - 1536;
const STRIDE: usize = RATE * 260 / 1000;
const MAX_AGE: usize = RATE * 4 / 10;

struct Frame {
    end: usize,
    queued: Instant,
    ending: bool,
    pcm: Vec<i16>,
}

enum Reply {
    Ready,
    #[cfg(test)]
    Separated,
    Hit {
        end: usize,
        queued: Instant,
        context: usize,
    },
}

pub(super) struct Rescue {
    tx: SyncSender<Frame>,
    rx: Receiver<Reply>,
    pub ready: bool,
    pub failed: bool,
    tail: VecDeque<i16>,
    total: usize,
    ending: bool,
    last: usize,
    #[cfg(test)]
    separated: usize,
}

impl Rescue {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::for_device(None)
    }
    pub fn for_device(device: Option<String>) -> Self {
        // Rendezvous only. Never queue additional audio behind slow inference.
        let (tx, input) = mpsc::sync_channel(0);
        let (output, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = worker(input, output, device.as_deref());
        });
        Self {
            tx,
            rx,
            ready: false,
            failed: false,
            tail: VecDeque::with_capacity(WINDOW),
            total: 0,
            ending: false,
            last: 0,
            #[cfg(test)]
            separated: 0,
        }
    }

    // Invalidate both pending worker replies and the previous phrase's audio.
    pub fn reset(&mut self, ending: bool) {
        self.ending = ending;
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
                #[cfg(test)]
                Ok(Reply::Separated) => self.separated += 1,
                Ok(Reply::Hit {
                    end,
                    queued,
                    context,
                }) => {
                    let age = self.total.saturating_sub(end);
                    if age <= MAX_AGE && queued.elapsed() <= Duration::from_millis(400) {
                        // Include the remainder of the worker's window and the
                        // speech that arrived while it was running, exactly once.
                        let start = self.tail.len().saturating_sub(age + context);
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
        if self.ready && self.total - self.last >= STRIDE && self.tail.len() >= RATE {
            if !varying_sound(self.tail.make_contiguous()) {
                self.last = self.total;
                return None;
            }
            let mut samples = vec![0; WINDOW - self.tail.len()];
            samples.extend(&self.tail);
            if self
                .tx
                .try_send(Frame {
                    end: self.total,
                    queued: Instant::now(),
                    ending: self.ending,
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

// The primary KWS stream always sees every sample. Only consider spending
// power on the second pass if at least three 20 ms frames stand out from
// the background. A single click, DC or stationary fan need no separation.
fn varying_sound(pcm: &[i16]) -> bool {
    let mut levels = [0u64; 32];
    for (level, frame) in levels.iter_mut().zip(pcm.rchunks_exact(320)) {
        *level = frame
            .iter()
            .map(|&x| i64::from(x).pow(2) as u64)
            .sum::<u64>()
            / 320;
    }
    levels.sort_unstable();
    levels[29] >= 24 * 24 && levels[29] > 2 * levels[6]
}

// Verify the same separated track that produced the keyword. A different
// speaker saying the word over the owner's ordinary speech must not qualify.
fn matched_context(detector: &mut Detector, track: &[i16]) -> Option<usize> {
    if track.iter().all(|v| *v == 0) {
        return None;
    }
    detector.stream = detector.model.create_stream();
    detector.tail.clear();
    detector.peak = 0.;
    detector.verifier.as_mut().unwrap().clear();
    let mut padded = track.to_vec();
    padded.resize(WINDOW + 3200, 0);
    for (i, chunk) in padded.chunks(WAKE_STEP).enumerate() {
        if let Some((word, prefix)) = detector.feed(chunk) {
            let hit = i * WAKE_STEP + chunk.len();
            // Synthetic trailing silence is neither a real pause nor part of
            // the recording. In that case use the full lookback at the hit.
            let lookback = if hit > WINDOW {
                WAKE_CONTEXT
            } else {
                prefix.len()
            };
            return (word == WAKE && hit + 4800 >= WINDOW)
                .then(|| (WINDOW + lookback).saturating_sub(hit));
        }
    }
    None
}

fn needs_separation(similarity: Option<f32>, ending: bool) -> bool {
    // A missed stop can leave the mic open. During an active turn keep
    // trying even when another speaker dominates. Neither cutoff is a
    // verification threshold: the isolated track still has to match.
    similarity.is_some_and(|s| s.is_finite() && s < 0.60 && (ending || s >= 0.07))
}

fn worker(
    input: Receiver<Frame>,
    output: mpsc::Sender<Reply>,
    device: Option<&str>,
) -> io::Result<()> {
    let root = Config::config_dir().join("speaker");
    let mut detector = Detector::load(false).map_err(io::Error::other)?;
    detector.verifier = Some(Verifier::for_device(device).map_err(io::Error::other)?);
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
            // This check only schedules GPU work. It never authorizes a
            // wake. Clear owner speech stays on the normal KWS path. When
            // voices may overlap, verify the keyword on the isolated track.
            let score = detector
                .verifier
                .as_ref()
                .and_then(|v| v.similarity(&frame.pcm));
            if !needs_separation(score, frame.ending) {
                continue;
            }
            #[cfg(test)]
            let _ = output.send(Reply::Separated);
            let raw: Vec<u8> = frame.pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
            writer.write_all(&raw)?;
            reader.read_exact(&mut bytes)?;
            for stream in bytes.chunks_exact(WINDOW * 2) {
                let track: Vec<_> = stream
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect();
                if let Some(context) = matched_context(&mut detector, &track) {
                    if output
                        .send(Reply::Hit {
                            end: frame.end,
                            queued: frame.queued,
                            context,
                        })
                        .is_err()
                    {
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
    fn gate_protects_stops_in_stronger_background_speech() {
        assert!(!needs_separation(Some(0.04), false));
        assert!(needs_separation(Some(0.04), true));
        for ending in [false, true] {
            assert!(needs_separation(Some(0.20), ending));
            assert!(!needs_separation(Some(0.80), ending));
            assert!(!needs_separation(Some(f32::NAN), ending));
            assert!(!needs_separation(None, ending));
        }
    }

    #[test]
    fn only_sustained_varying_sound_needs_a_second_pass() {
        let mut audio = vec![0; WINDOW];
        assert!(!varying_sound(&audio));
        audio[WINDOW - 400] = i16::MIN;
        assert!(!varying_sound(&audio));
        audio.fill(200);
        assert!(!varying_sound(&audio));
        audio.fill(5);
        audio[WINDOW - 1600..].fill(37);
        assert!(varying_sound(&audio));
    }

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
            ending: false,
            last: 0,
            #[cfg(test)]
            separated: 0,
        };
        let hit = |end, queued| Reply::Hit {
            end,
            queued,
            context: WAKE_CONTEXT,
        };
        output.send(hit(0, Instant::now())).unwrap();
        assert!(r.feed(&vec![1; MAX_AGE + 1]).is_none());
        output
            .send(hit(r.total, Instant::now() - Duration::from_secs(1)))
            .unwrap();
        assert!(r.feed(&[1]).is_none());
        output.send(hit(r.total, Instant::now())).unwrap();
        let kept = r.feed(&[2; 520]).unwrap();
        assert_eq!(kept.len(), WAKE_CONTEXT + 520);
        assert_eq!(&kept[WAKE_CONTEXT..], &[2; 520]);
        output
            .send(Reply::Hit {
                end: r.total,
                queued: Instant::now(),
                context: WAKE_CONTEXT + 320,
            })
            .unwrap();
        let kept = r.feed(&[3; 320]).unwrap();
        assert_eq!(kept.len(), WAKE_CONTEXT + 320 + 320);
        assert!(kept.ends_with(&[3; 320]));
        output.send(hit(r.total, Instant::now())).unwrap();
        r.reset(false);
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
            r.reset(false);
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

#[cfg(test)]
#[test]
#[ignore = "wall-clock A/B using SPEAKY_POWER_DIR and requested sample sequence, never touches the mic"]
fn power_replay() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let root = std::path::PathBuf::from(std::env::var("SPEAKY_POWER_DIR").unwrap());
    let mut gpu = Rescue::new();
    let boot = Instant::now();
    while !gpu.ready {
        gpu.feed(&[]);
        assert!(!gpu.failed && boot.elapsed().as_secs() < 45);
        std::thread::sleep(Duration::from_millis(10));
    }
    let epoch = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    };
    for mode in std::env::var("SPEAKY_POWER_SEQ").unwrap().split(',') {
        let (kind, clip) = mode.split_once('-').unwrap();
        let raw = std::fs::read(root.join(format!("{clip}.pcm"))).unwrap();
        let pcm: Vec<i16> = raw
            .chunks_exact(2)
            .map(|v| i16::from_le_bytes([v[0], v[1]]))
            .collect();
        let mut normal = Detector::load(false).unwrap();
        normal.verifier = Some(Verifier::load().unwrap());
        normal.strict = kind == "gpu";
        assert!(matches!(kind, "idle" | "base" | "gpu" | "end"));
        let before = gpu.separated;
        gpu.reset(kind == "end");
        let start = Instant::now();
        let begin = epoch();
        for (i, chunk) in pcm.chunks(1040).enumerate() {
            let due = Duration::from_millis(65 * (i as u64 + 1));
            std::thread::sleep(due.saturating_sub(start.elapsed()));
            if kind != "idle" {
                let _ = normal.feed(chunk);
            }
            if matches!(kind, "gpu" | "end") {
                let _ = gpu.feed(chunk);
            }
        }
        assert!(!gpu.failed);
        println!(
            "POWER {mode} {begin} {} {}",
            epoch(),
            gpu.separated - before
        );
    }
}

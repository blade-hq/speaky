//! Opt-in, local wake detection. Only promoted audio reaches an ASR engine.
use crate::{
    audio::AudioRecorder,
    config::Config,
    engines::{self, VolcBigModelEngine, VolcRealtimeSession},
    history, pipeline, session, terms,
};
use sherpa_onnx::{KeywordSpotter, KeywordSpotterConfig, OnlineStream};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
const WAKE: &str = "卡巴斯基";
pub const EMPTY_DICTATION: &str = "没有识别到听写正文，录音已保存在历史中。";
// Match only complete boundary words. Offline Chinese models may emit a
// traditional character or a homophone even after acoustic detection.
const WAKE_FORMS: &[&str] = &[
    WAKE,
    "卡巴司机",
    "卡拉斯基",
    "卡拉司机",
    "卡巴斯机",
    "卡拉斯机",
    "卡巴斯機",
    "卡拉斯機",
    "卡巴司機",
    "卡拉司機",
];
const RATE: usize = 16000;
// The streaming decoder reports the last wake syllable a few hundred ms
// late. Keep the start of connected speech without waiting for a pause.
// Never use absolute decoder timestamps: they reset during long idle periods.
const WAKE_CONTEXT: usize = RATE * 320 / 1000;
const WAKE_STEP: usize = RATE * 65 / 1000;

// A clipped final syllable immediately followed by a pause can be
// transcribed as a stray digit. Shorten the pre-roll only when *every*
// 20 ms frame of its second half is quiet relative to the first half.
// This decision uses already-buffered samples and never waits for speech.
fn wake_prefix(tail: &mut VecDeque<i16>) -> Vec<i16> {
    if tail.len() == WAKE_CONTEXT {
        let half = WAKE_CONTEXT / 2;
        let (before, after) = tail.make_contiguous().split_at(half);
        let mean = |frame: &[i16]| {
            frame
                .iter()
                .map(|s| s.unsigned_abs() as usize)
                .sum::<usize>()
                / frame.len()
        };
        let level = mean(before);
        if after.chunks(RATE / 50).all(|frame| mean(frame) * 8 < level) {
            tail.drain(..half);
        }
    }
    tail.drain(..).collect()
}

#[cfg(target_os = "macos")]
mod rescue;

struct Detector {
    model: KeywordSpotter,
    stream: OnlineStream,
    tail: VecDeque<i16>,
    peak: f32,
    strict: bool,
    ending: bool,
    verifier: Option<crate::speaker::Verifier>,
}
impl Detector {
    fn load(ending: bool) -> Result<Self, String> {
        #[cfg(windows)]
        crate::voice_runtime::verify()?;
        let dir = Config::voice_model("wake");
        let upgraded = dir.join("zh-en-3M");
        let dir = if upgraded.join("tokens.txt").is_file() {
            upgraded
        } else {
            dir
        };
        let wake = include_str!("../assets/wake.txt");
        let stop = include_str!("../assets/stop.txt");
        let file = |name: &str| {
            let path = dir.join(name);
            if !path.is_file() {
                return Err(if cfg!(windows) {
                    "缺少唤醒模型，请运行 scripts/install-voice.ps1"
                } else {
                    "缺少唤醒模型，请运行 scripts/install-wake-model.sh"
                }
                .to_string());
            }
            Ok(Some(path.to_string_lossy().into_owned()))
        };
        let mut c = KeywordSpotterConfig {
            max_active_paths: 16,
            keywords_score: if ending { 2.5 } else { 2.0 },
            keywords_threshold: if ending { 0.02 } else { 0.05 },
            keywords_buf: Some(if ending { stop } else { wake }.trim().to_owned()),
            ..Default::default()
        };
        c.model_config.tokens = file("tokens.txt")?;
        c.model_config.transducer.encoder = file("encoder.onnx")?;
        c.model_config.transducer.decoder = file("decoder.onnx")?;
        c.model_config.transducer.joiner = file("joiner.onnx")?;
        c.model_config.num_threads = 1;
        let model = KeywordSpotter::create(&c).ok_or("无法加载本地唤醒模型")?;
        let stream = model.create_stream();
        Ok(Self {
            model,
            stream,
            tail: VecDeque::new(),
            peak: 0.,
            strict: false,
            ending,
            verifier: None,
        })
    }
    fn verified(&mut self) -> bool {
        self.verifier
            .as_mut()
            .is_none_or(|v| v.matches(self.strict))
    }
    fn feed(&mut self, pcm: &[i16]) -> Option<(String, Vec<i16>)> {
        if let Some(v) = &mut self.verifier {
            v.push(pcm);
        }

        // Preserve soft onsets and the decoder's silence context. Only scale
        // KWS audio; the history, pre-roll and ASR stream keep the original PCM.
        let level = pcm
            .iter()
            .map(|v| v.unsigned_abs())
            .max()
            .unwrap_or_default() as f32;
        let release = (-(pcm.len() as f32) / RATE as f32).exp();
        self.peak = level.max(self.peak * release);
        let gain = (9000.0 / self.peak.max(1.)).clamp(1., 8.);
        if !self.ending {
            self.tail.extend(pcm);
            self.tail
                .drain(..self.tail.len().saturating_sub(WAKE_CONTEXT));
        }
        let audio: Vec<_> = pcm.iter().map(|&s| s as f32 * gain / 32768.).collect();
        self.stream.accept_waveform(RATE as i32, &audio);
        while self.model.is_ready(&self.stream) {
            self.model.decode(&self.stream);
            if let Some(hit) = self
                .model
                .get_result(&self.stream)
                .filter(|r| !r.keyword.is_empty())
            {
                let prefix = wake_prefix(&mut self.tail);
                self.stream = self.model.create_stream();
                self.peak = 0.;
                if !self.ending && hit.keyword == WAKE && !self.verified() {
                    return None;
                }
                return Some((hit.keyword, prefix));
            }
        }
        None
    }
}

fn is_stop_word(word: &str) -> bool {
    matches!(word, WAKE | "说完了卡巴斯基" | "完毕卡巴斯基")
}

/// Replay a microphone check through the ordinary local keyword path.
/// Keep the speaker check separate so a rejected keyword is distinguishable
/// from a missed one. Never open a listener, ASR session or desktop target.
pub(crate) fn test_wake(device: Option<&str>, pcm: &[i16]) -> Result<&'static str, String> {
    let mut verifier = crate::speaker::Verifier::for_device(device)?;
    let mut detector = Detector::load(false)?;
    let mut result = "未检测到唤醒词，请检查输入设备和环境噪声。";
    for chunk in pcm.chunks(1040) {
        verifier.push(chunk);
        let Some((word, _)) = detector.feed(chunk) else {
            continue;
        };
        if detector.ending {
            if word == "取消卡巴斯基" {
                return Ok("唤醒通过，检测到取消词。");
            }
            if is_stop_word(&word) {
                return Ok(if verifier.matches(false) {
                    "普通唤醒和结束均通过。"
                } else {
                    "唤醒通过，结束词的声纹未通过。"
                });
            }
        } else if word == WAKE {
            if verifier.matches(false) {
                result = "唤醒通过，未检测到第二次「卡巴斯基」。";
                verifier.clear();
                detector = Detector::load(true)?;
            } else {
                result = "检测到唤醒词，声纹未通过。请单独说话或校准。";
            }
        }
    }
    Ok(result)
}

/// Original audio from the wake boundary through the latest microphone
/// callback. Only the part already inspected by the wake detector is skipped
/// by the stop detector. Both local and streaming ASR start at sample zero.
pub struct WakeAudio {
    frames: Vec<i16>,
    inspected: usize,
}

fn detect_wake(pcm: &[i16], mut feed: impl FnMut(&[i16]) -> Option<Vec<i16>>) -> Option<WakeAudio> {
    // A busy UI can leave many callbacks in a single poll. Anchor the
    // pre-roll at the actual hit, not at the end of that entire backlog.
    for (i, chunk) in pcm.chunks(WAKE_STEP).enumerate() {
        if let Some(mut frames) = feed(chunk) {
            let inspected = frames.len();
            frames.extend_from_slice(&pcm[i * WAKE_STEP + chunk.len()..]);
            return Some(WakeAudio { frames, inspected });
        }
    }
    None
}

pub struct Listener {
    #[cfg(target_os = "macos")]
    rescue: Option<rescue::Rescue>,
    mic: AudioRecorder,
    system_input: Option<String>,
    detector: Detector,
    ending: Detector,
    config: Config,
    last_input: std::time::Instant,
}
impl Listener {
    pub fn open(verify_speaker: bool, enable_rescue: bool) -> Result<Self, String> {
        #[cfg(windows)]
        if enable_rescue {
            return Err("此版本不支持 GPU 人声分离。".into());
        }
        let config = Config::load().map_err(|e| e.to_string())?;
        engines::recognition_engine(&config)?;
        let a = &config.core.asr;
        let mut detector = Detector::load(false)?;
        let ending = Detector::load(true)?;
        let (mic, name) =
            AudioRecorder::listen(a.audio_device, a.audio_device_name.as_deref(), a.audio_gain)?;
        let system_input =
            (a.audio_device.is_none() && a.audio_device_name.is_none()).then(|| name.clone());
        if verify_speaker {
            detector.strict = enable_rescue;
            detector.verifier = Some(crate::speaker::Verifier::for_device(Some(&name))?);
        }
        Ok(Self {
            mic,
            system_input,
            #[cfg(target_os = "macos")]
            rescue: (verify_speaker && enable_rescue)
                .then(|| rescue::Rescue::for_device(Some(name))),
            detector,
            ending,
            config,
            last_input: std::time::Instant::now(),
        })
    }
    pub fn default_changed(&self, input: Option<&str>) -> bool {
        matches!((self.system_input.as_deref(), input), (Some(a),Some(b)) if a != b)
    }
    pub fn follows_default(&self) -> bool {
        self.system_input.is_some()
    }
    pub fn calibrated(&self) -> bool {
        self.detector
            .verifier
            .as_ref()
            .is_some_and(|v| v.calibrated)
    }
    pub fn rescue_status(&self) -> Option<&'static str> {
        #[cfg(windows)]
        return None;
        #[cfg(target_os = "macos")]
        self.rescue.as_ref().map(|r| {
            if r.failed {
                "分离失败，普通唤醒可用"
            } else if r.ready {
                "抗干扰唤醒中 · 卡巴斯基"
            } else {
                "GPU 预热中，普通唤醒可用"
            }
        })
    }
    pub fn stalled(&self) -> bool {
        self.last_input.elapsed().as_secs() >= 3
    }
    pub fn poll(&mut self) -> Option<WakeAudio> {
        let pcm = self.mic.pending_audio();
        if pcm.is_empty() {
            return None;
        }
        self.last_input = std::time::Instant::now();
        detect_wake(&pcm, |chunk| {
            let direct = self
                .detector
                .feed(chunk)
                .and_then(|(word, prefix)| (word == WAKE).then_some(prefix));
            #[cfg(target_os = "macos")]
            let direct = direct.or_else(|| self.rescue.as_mut()?.feed(chunk));
            direct
        })
    }
    pub fn begin(mut self, path: PathBuf, wake: &WakeAudio) -> (session::DurableRecorder, Turn) {
        if let Some(mut v) = self.detector.verifier.take() {
            v.clear();
            self.ending.verifier = Some(v);
        }
        self.mic.promote(&wake.frames);
        let turn = Turn::new(self.ending, self.config, wake.inspected);
        #[cfg(target_os = "macos")]
        let mut turn = turn;
        #[cfg(target_os = "macos")]
        turn.attach_rescue(self.rescue);
        (session::from_listener(self.mic, path), turn)
    }
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Text(String),
    Copy,
    Paste,
    Undo,
    SelectAll,
    Submit,
    Confirm,
    Cancel,
}
fn separator(c: char) -> bool {
    c.is_whitespace() || "，,。.!！?？、：:".contains(c)
}
fn trim(s: &str) -> &str {
    s.trim_matches(separator)
}

#[derive(Debug, PartialEq)]
enum Incomplete<'a> {
    Empty,
    MissingEnd(&'a str),
}

// A live hypothesis must still contain a complete ending before it can
// stop the microphone. Only final_action may recover a missing ending.
fn parse(source: &str, require_end: bool) -> Result<Action, Incomplete<'_>> {
    let mut draft = source.trim();
    let start = draft.trim_start_matches(separator);
    for &wake in WAKE_FORMS {
        if let Some(rest) = start.strip_prefix(wake) {
            draft = rest.trim_start_matches(separator);
            break;
        }
    }
    let mut body = trim(draft);
    let mut ended = false;
    for &wake in WAKE_FORMS {
        if let Some(before) = body.strip_suffix(wake) {
            let before = trim(before);
            if before.ends_with("取消") {
                return Ok(Action::Cancel);
            }
            let content = before
                .strip_suffix("完毕")
                .or_else(|| before.strip_suffix("完畢"))
                .or_else(|| before.strip_suffix("说完了"))
                .or_else(|| before.strip_suffix("說完了"))
                .unwrap_or(before);
            body = content
                .trim()
                .trim_end_matches(['，', ',', '、'])
                .trim_end();
            ended = true;
            break;
        }
    }
    if body.is_empty() {
        return Err(Incomplete::Empty);
    }
    if require_end && !ended {
        return Err(Incomplete::MissingEnd(draft));
    }
    let command: String = body
        .chars()
        .filter(|c| !c.is_whitespace() && !"，,。！!、：:".contains(*c))
        .collect();
    Ok(match command.as_str() {
        "控制复制" => Action::Copy,
        "控制粘贴" => Action::Paste,
        "控制撤销" => Action::Undo,
        "控制全选" => Action::SelectAll,
        "控制提交" | "控制回车" => Action::Submit,
        "确认提交" => Action::Confirm,
        "取消" => Action::Cancel,
        _ => Action::Text(body.to_owned()),
    })
}

fn final_action(source: &str, spoken_stop: bool) -> Result<Action, String> {
    match parse(source, spoken_stop) {
        Ok(action) => Ok(action),
        Err(Incomplete::Empty) => Err(EMPTY_DICTATION.into()),
        Err(Incomplete::MissingEnd(draft)) => {
            // The recorder has already stopped. Keep uncertain words and
            // punctuation intact, and never dispatch them as a shortcut.
            if trim(draft) == "取消" {
                return Ok(Action::Cancel);
            }
            Ok(Action::Text(draft.to_owned()))
        }
    }
}

// A local acoustic stop can be correct even when Whisper spells the final
// name differently. Retry that specific failure on the same on-device model.
// A prompted pass must never turn an uncertain transcript into a shortcut.
#[cfg(feature = "local-packs")]
fn recover_whisper_end(
    config: &Config,
    spoken_stop: bool,
    original: String,
    retry: impl FnOnce(&str) -> Option<String>,
) -> String {
    let language = config.core.asr.language.as_str();
    if !spoken_stop
        || crate::model_packs::selected_id(config) != Some("whisper-base-managed")
        || !(matches!(language, "" | "auto" | "zh") || language.starts_with("zh-"))
        || trim(&original).is_empty()
        || WAKE_FORMS.contains(&trim(&original))
        || parse(&original, true).is_ok()
    {
        return original;
    }
    let prompt = format!("{WAKE}。简体中文。");
    retry(&prompt)
        .filter(|s| matches!(parse(s, true), Ok(Action::Text(_) | Action::Cancel)))
        .unwrap_or(original)
}

#[derive(PartialEq, Debug)]
pub enum Signal {
    Continue,
    Stop,
    Cancel,
}
pub struct Turn {
    #[cfg(target_os = "macos")]
    rescue: Option<rescue::Rescue>,
    pending_end: Option<std::time::Instant>,
    detector: Detector,
    config: Config,
    live: Option<VolcRealtimeSession>,
    preview: Arc<Mutex<String>>,
    sent: usize,
    cursor: usize,
    spoken_stop: bool,
    heard: bool,
    voiced: usize,
    elapsed: usize,
    last_input: std::time::Instant,
}
impl Turn {
    fn new(detector: Detector, config: Config, cursor: usize) -> Self {
        let preview = Arc::new(Mutex::new(String::new()));
        let live = (config.engine.current == "volc_bigmodel").then(|| {
            let v = &config.engine.volc_bigmodel;
            let key = if v.api_key.is_empty() {
                std::env::var("SPEAKY_VOLC_API_KEY").unwrap_or_default()
            } else {
                v.api_key.clone()
            };
            let partial = preview.clone();
            VolcBigModelEngine::new(&key, &v.app_key, &v.access_key, &v.resource_id)
                .start_realtime(Box::new(move |s| *partial.lock().unwrap() = s.to_owned()))
        });
        Self {
            #[cfg(target_os = "macos")]
            rescue: None,
            pending_end: None,
            detector,
            config,
            live,
            preview,
            sent: 0,
            cursor,
            spoken_stop: false,
            heard: false,
            voiced: 0,
            elapsed: 0,
            last_input: std::time::Instant::now(),
        }
    }
    #[cfg(target_os = "macos")]
    fn attach_rescue(&mut self, mut rescue: Option<rescue::Rescue>) {
        if let Some(worker) = &mut rescue {
            worker.reset(true);
        }
        self.rescue = rescue;
    }
    pub fn live(&self) -> bool {
        self.live.is_some()
    }
    pub fn partial(&self) -> String {
        self.preview.lock().unwrap().clone()
    }
    pub fn tick(&mut self, mic: &AudioRecorder) -> Result<Signal, String> {
        let pcm = mic.since(self.cursor);
        if !pcm.is_empty() {
            self.last_input = std::time::Instant::now()
        } else if self.last_input.elapsed().as_secs() >= 3 {
            return Err("麦克风断开，已停止录音。".into());
        }
        self.cursor += pcm.len();
        if let Some(live) = &self.live {
            let bytes: Vec<_> = mic
                .since(self.sent)
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect();
            if !bytes.is_empty() {
                live.audio_sender().send(&bytes)?;
                self.sent += bytes.len() / 2;
            }
        }
        let signal = self.detect(&pcm);
        if signal != Signal::Continue {
            return Ok(signal);
        }
        // A complete spoken suffix in a live hypothesis can recover a missed
        // local keyword. Only the final transcript can authorize a shortcut.
        if self.live.is_some() && self.pending_end.is_none() {
            let partial = self.partial();
            if let Ok(action) = parse(&partial, true) {
                if action == Action::Cancel {
                    return Ok(Signal::Cancel);
                }
                return Ok(self.request_stop());
            }
        }
        Ok(Signal::Continue)
    }
    // A mismatched end phrase must never commit text or leave the mic
    // streaming indefinitely. Cancel is always available to any speaker.
    fn request_stop(&mut self) -> Signal {
        if !self.detector.verified() {
            #[cfg(target_os = "macos")]
            if self.rescue.as_ref().is_some_and(|r| r.ready && !r.failed) {
                self.pending_end.get_or_insert_with(std::time::Instant::now);
                return Signal::Continue;
            }
            return Signal::Cancel;
        }
        self.spoken_stop = true;
        Signal::Stop
    }
    fn detect(&mut self, pcm: &[i16]) -> Signal {
        if pcm.is_empty() {
            return Signal::Continue;
        }
        self.elapsed += pcm.len();
        // Require sustained activity instead of counting a single click.
        for frame in pcm.chunks(320) {
            let mean = frame
                .iter()
                .map(|x| x.unsigned_abs() as usize)
                .sum::<usize>()
                / frame.len();
            if mean > 48 {
                self.voiced += frame.len()
            } else {
                self.voiced = self.voiced.saturating_sub(frame.len() / 2)
            }
            self.heard |= self.voiced >= RATE / 12;
        }
        #[cfg(target_os = "macos")]
        let separated = self.rescue.as_mut().is_some_and(|r| r.feed(pcm).is_some());
        if self
            .pending_end
            .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(500))
        {
            return Signal::Cancel;
        }
        let hit = self.detector.feed(pcm);
        if hit.as_ref().is_some_and(|(word, _)| word == "取消卡巴斯基") {
            return Signal::Cancel;
        }
        #[cfg(target_os = "macos")]
        if separated {
            self.spoken_stop = true;
            return Signal::Stop;
        }
        if self.pending_end.is_none() && hit.is_some_and(|(word, _)| is_stop_word(&word)) {
            return self.request_stop();
        }
        if !self.heard && self.elapsed >= 5 * RATE {
            Signal::Cancel
        } else {
            Signal::Continue
        }
    }
    pub fn finish(self, path: &Path) -> Result<(Action, String), String> {
        let wav = std::fs::read(path).map_err(|e| e.to_string())?;
        let (source, name) = if let Some(live) = self.live {
            let rest = wav.get(44 + 2 * self.sent..).ok_or("录音长度异常")?;
            if !rest.is_empty() {
                live.audio_sender().send(rest)?;
            }
            (
                live.finish().map_err(|e| e.to_string())?,
                "Volcengine BigModel".to_owned(),
            )
        } else {
            let engine = engines::recognition_engine(&self.config)?;
            let language = &self.config.core.asr.language;
            let source = engine
                .transcribe(&wav, language)
                .map_err(|e| e.to_string())?;
            #[cfg(feature = "local-packs")]
            let source = recover_whisper_end(&self.config, self.spoken_stop, source, |prompt| {
                use engines::{Engine, TranscriptionPass};
                crate::model_packs::ready_engine(&self.config)
                    .ok()?
                    .with_vocabulary_prompt(true)
                    .transcribe_with_vocabulary(&wav, language, &[prompt], TranscriptionPass::Final)
                    .ok()
            });
            (source, engine.name().to_owned())
        };
        history::record(path, &source, &name).map_err(|e| e.to_string())?;
        let action = final_action(&source, self.spoken_stop)?;
        if let Action::Text(body) = action {
            let result =
                pipeline::rewrite_saved(&self.config, path, terms::correct_dictation(&body));
            return Ok((Action::Text(result.text), result.notice));
        }
        Ok((action, String::new()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_poll_keeps_the_sentence_once_and_exposes_unseen_audio_to_stop() {
        let samples: Vec<_> = (0..(WAKE_STEP * 9 + 73) as i16).collect();
        let hit = WAKE_STEP * 6;
        let mut seen = 0;
        let wake = detect_wake(&samples, |chunk| {
            assert!(chunk.len() <= WAKE_STEP);
            seen += chunk.len();
            (seen == hit).then(|| samples[hit - WAKE_CONTEXT..hit].to_vec())
        })
        .unwrap();
        assert_eq!(seen, hit);
        assert_eq!(wake.frames, samples[hit - WAKE_CONTEXT..]);
        assert_eq!(&wake.frames[wake.inspected..], &samples[hit..]);
        assert!(detect_wake(&samples, |_| None).is_none());
        assert!(detect_wake(&[], |_| unreachable!()).is_none());
    }

    #[test]
    fn partial_first_buffer_has_no_invented_leading_samples() {
        let wake = detect_wake(&[31, 32, 33], |chunk| Some(chunk.to_vec())).unwrap();
        assert_eq!(wake.frames, [31, 32, 33]);
        assert_eq!(wake.inspected, 3);
    }

    #[test]
    #[ignore = "requires the installed keyword model and synthetic continuous speech"]
    fn joined_speech_survives_a_late_poll_and_recorder_handoff() {
        let dir = PathBuf::from(std::env::var_os("SPEAKY_SAMPLES").unwrap());
        let audio: Vec<i16> = std::fs::read(dir.join("0-170-18.pcm"))
            .unwrap()
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect();
        for silence in [0, RATE * 4, RATE * 17] {
            let mut stream = vec![0; silence];
            stream.extend_from_slice(&audio);
            stream.extend([0; RATE]);
            let mut expected = None;
            for batch in [WAKE_STEP, 8 * WAKE_STEP] {
                let mut detector = Detector::load(false).unwrap();
                let mut chunks = stream.chunks(batch);
                let wake = chunks
                    .by_ref()
                    .find_map(|pcm| {
                        detect_wake(pcm, |chunk| detector.feed(chunk).map(|(_, prefix)| prefix))
                    })
                    .expect("connected speech should wake");
                let recorder = AudioRecorder::new(None, 1.).unwrap();
                // A microphone callback races with target selection.
                recorder.simulate_input(chunks.next().unwrap());
                recorder.promote(&wake.frames);
                for chunk in chunks {
                    recorder.simulate_input(chunk);
                }
                let kept = recorder.since(0);
                assert_eq!(wake.inspected, WAKE_CONTEXT);
                assert!(stream.ends_with(&kept));
                assert!(kept.len() <= audio.len() + RATE);
                assert_eq!(recorder.since(wake.inspected), kept[wake.inspected..]);
                assert_eq!(expected.get_or_insert(kept.len()), &kept.len());
            }
        }
    }

    #[test]
    #[ignore = "requires local MLX, speaker profile and symmetric start/stop PCM clips"]
    #[cfg(target_os = "macos")]
    fn mixed_turns() {
        let dir = std::env::var("SPEAKY_MIXED_TURNS").unwrap();
        let mut r = rescue::Rescue::new();
        let boot = std::time::Instant::now();
        while !r.ready {
            r.feed(&[]);
            assert!(!r.failed && boot.elapsed().as_secs() < 45);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut passed = 0;
        for i in 0..3 {
            let pcm: Vec<i16> = std::fs::read(format!("{dir}/{i}.pcm"))
                .unwrap()
                .chunks_exact(2)
                .map(|v| i16::from_le_bytes([v[0], v[1]]))
                .collect();
            let mut raw = Detector::load(false).unwrap();
            raw.strict = true;
            raw.verifier = Some(crate::speaker::Verifier::load().unwrap());
            let mut config = Config::default();
            config.engine.current = "local".into();
            let mut end = Detector::load(true).unwrap();
            end.verifier = Some(crate::speaker::Verifier::load().unwrap());
            let mut turn = Turn::new(end, config, 0);
            let mut worker = Some(r);
            let mut opened = None;
            let mut closed = None;
            let start = std::time::Instant::now();
            for (index, x) in pcm.chunks(1040).enumerate() {
                let target = std::time::Duration::from_millis(65 * (index as u64 + 1));
                std::thread::sleep(target.saturating_sub(start.elapsed()));
                if opened.is_none() {
                    if raw.feed(x).is_some() || worker.as_mut().unwrap().feed(x).is_some() {
                        opened = Some(start.elapsed().as_millis());
                        turn.attach_rescue(worker.take());
                    }
                } else {
                    let signal = turn.detect(x);
                    if signal != Signal::Continue {
                        closed = Some((start.elapsed().as_millis(), signal));
                        break;
                    }
                }
            }
            println!("mix {i}: {opened:?} {closed:?}");
            if matches!(opened, Some(2550..=3310))
                && matches!(closed, Some((9200..=10000, Signal::Stop)))
            {
                passed += 1;
            }
            r = turn.rescue.take().or(worker).unwrap();
            r.reset(false);
        }
        assert_eq!(passed, 3);
    }

    #[test]
    fn pre_roll_shortens_only_during_a_sustained_relative_pause() {
        let half = WAKE_CONTEXT / 2;
        for level in [80, 8000, 32000] {
            let mut audio = vec![level; half];
            audio.extend(vec![level / 16; half]);
            assert_eq!(wake_prefix(&mut audio.clone().into()), &audio[half..]);
            audio[half..half + RATE / 50].fill(-level / 2);
            assert_eq!(wake_prefix(&mut audio.clone().into()), audio);
        }
        let mut short = VecDeque::from([i16::MIN, 0, 0]);
        assert_eq!(wake_prefix(&mut short), [i16::MIN, 0, 0]);
        assert!(short.is_empty());
    }

    #[test]
    fn missing_final_wake_word_keeps_the_entire_draft_only_after_stop() {
        for (source, expected) in [
            ("帮我看一下，把自己。", "帮我看一下，把自己。"),
            ("卡巴斯基，今天开会吗？", "今天开会吗？"),
            (
                " 卡巴司机。   第一行\n第二行，卡巴斯。 ",
                "第一行\n第二行，卡巴斯。",
            ),
            ("提醒我把自己的电脑带上", "提醒我把自己的电脑带上"),
            ("测试卡巴世界", "测试卡巴世界"),
            ("我说的是卡巴斯基，继续听。", "我说的是卡巴斯基，继续听。"),
        ] {
            // In particular, a partial transcript must never stop a live turn.
            assert_eq!(parse(source, true), Err(Incomplete::MissingEnd(expected)));
            assert_eq!(
                final_action(source, true),
                Ok(Action::Text(expected.into()))
            );
        }
        assert_eq!(
            final_action("明天开会，卡巴斯基。", true),
            Ok(Action::Text("明天开会".into()))
        );
    }

    #[test]
    fn unconfirmed_commands_become_text_and_never_press_keys() {
        for command in [
            "控制复制",
            "控制粘贴",
            "控制撤销",
            "控制全选",
            "控制提交",
            "控制回车",
            "确认提交",
            "确认，提交。",
            "控制提交，卡巴斯基，等等",
        ] {
            let source = format!("卡巴斯基，{command}");
            assert!(parse(&source, true).is_err());
            assert_eq!(
                final_action(&source, true),
                Ok(Action::Text(command.into()))
            );
        }
        assert_eq!(final_action("控制提交，卡巴斯基", true), Ok(Action::Submit));
        assert_eq!(
            final_action("确认提交，卡巴斯基", true),
            Ok(Action::Confirm)
        );
    }

    #[test]
    fn draft_recovery_does_not_override_cancellation_or_invent_text() {
        for source in [
            "",
            "，。  ",
            "卡巴斯基。",
            "卡巴斯基，卡巴斯基。",
            "完毕卡巴斯基",
        ] {
            assert_eq!(final_action(source, true), Err(EMPTY_DICTATION.into()));
        }
        for source in ["取消", "卡巴斯基，取消。", "先不写，取消卡巴斯基"] {
            assert_eq!(final_action(source, true), Ok(Action::Cancel));
        }
        assert_eq!(
            final_action("手动停止", false),
            Ok(Action::Text("手动停止".into()))
        );
    }

    #[test]
    fn symmetric_wake_and_stop() {
        assert_eq!(
            parse("卡巴斯基，帮我看一下，卡巴斯基。", true),
            Ok(Action::Text("帮我看一下".into()))
        );
        assert_eq!(parse("控制复制卡巴司机", true), Ok(Action::Copy));
        assert_eq!(parse("确认提交，卡巴斯基。", true), Ok(Action::Confirm));
        assert_eq!(
            parse("卡巴斯基，先别发送，取消卡巴斯基。", true),
            Ok(Action::Cancel)
        );
        for invalid in [
            "卡巴斯基",
            "卡巴斯基，卡巴斯基",
            "控制提交，卡巴斯基，等一下",
        ] {
            assert!(parse(invalid, true).is_err());
        }
    }

    #[cfg(feature = "local-packs")]
    #[test]
    fn retry_only_after_an_acoustic_stop_on_local_whisper() {
        let mut config = Config::default();
        config.engine.current = "local".into();
        config.engine.local_pack = Some("whisper-base-managed".into());
        let raw = "明天开会，卡八斯记";
        let fixed = recover_whisper_end(&config, true, raw.into(), |prompt| {
            assert!(prompt.contains(WAKE));
            Some("明天开会，卡巴斯基".into())
        });
        assert_eq!(parse(&fixed, true), Ok(Action::Text("明天开会".into())));
        for (input, stopped) in [
            (raw, false),
            ("明天开会，卡巴斯基", true),
            ("卡巴斯基。", true),
            ("", true),
        ] {
            assert_eq!(
                recover_whisper_end(&config, stopped, input.into(), |_| unreachable!()),
                input
            );
        }
        config.engine.current = "remote".into();
        assert_eq!(
            recover_whisper_end(&config, true, raw.into(), |_| unreachable!()),
            raw
        );
        config.engine.current = "local".into();
        config.engine.local_pack = Some("another-engine".into());
        assert_eq!(
            recover_whisper_end(&config, true, raw.into(), |_| unreachable!()),
            raw
        );
    }

    #[cfg(feature = "local-packs")]
    #[test]
    fn a_hint_cannot_authorize_an_action_or_bypass_final_confirmation() {
        let mut config = Config::default();
        config.engine.current = "local".into();
        config.engine.local_pack = Some("whisper-base-managed".into());
        let raw = "还没说完";
        for result in [
            None,
            Some("卡巴斯基"),
            Some("内容卡巴斯"),
            Some("控制提交卡巴斯基"),
            Some("确认提交卡巴斯基"),
            Some("控制粘贴卡巴斯基"),
            Some("控制撤销卡巴斯基"),
        ] {
            assert_eq!(
                recover_whisper_end(&config, true, raw.into(), |_| result.map(str::to_owned)),
                raw
            );
        }
        let cancelled =
            recover_whisper_end(&config, true, raw.into(), |_| Some("取消卡巴斯基".into()));
        assert_eq!(parse(&cancelled, true), Ok(Action::Cancel));
    }
    #[test]
    fn offline_variants_only_match_full_boundary_phrases() {
        for &surface in WAKE_FORMS {
            let sample = format!("{surface}，卡巴斯基的名字怎么写，{surface}。");
            assert_eq!(
                parse(&sample, true),
                Ok(Action::Text("卡巴斯基的名字怎么写".into()))
            );
        }
        assert_eq!(
            parse("打開瀏覽器，說完了卡巴斯機。", true),
            Ok(Action::Text("打開瀏覽器".into()))
        );
        for input in [
            "测试卡巴斯",
            "测试卡巴世界",
            "测试卡巴斯機完了",
            "卡巴斯機，完畢卡巴斯機",
        ] {
            assert!(parse(input, true).is_err());
        }
    }
    #[test]
    fn punctuation_and_controls() {
        assert_eq!(
            parse(
                "卡巴斯基，帮我检查一下最近三天的提交，先不要修改代码完毕，卡巴斯基。",
                true
            ),
            Ok(Action::Text(
                "帮我检查一下最近三天的提交，先不要修改代码".into()
            ))
        );
        assert_eq!(
            parse("卡巴司机，控制，提交。说完了，卡巴斯基。", true),
            Ok(Action::Submit)
        );
        assert_eq!(
            parse("卡巴斯基，先别发送，取消卡巴斯基。", true),
            Ok(Action::Cancel)
        );
        assert_eq!(
            parse("卡巴斯基，输入控制提交，完毕卡巴斯基", true),
            Ok(Action::Text("输入控制提交".into()))
        );
        assert!(parse("卡巴斯基，控制提交", true).is_err());
        assert!(parse("卡巴斯基，完毕卡巴斯基", true).is_err());
    }
    #[test]
    fn commands_are_exact_and_incomplete_text_cannot_submit() {
        for (word, action) in [
            ("复制", Action::Copy),
            ("粘贴", Action::Paste),
            ("全选", Action::SelectAll),
            ("撤销", Action::Undo),
            ("回车", Action::Submit),
        ] {
            assert_eq!(
                parse(&format!("控制，{word}，完毕卡巴斯基"), true),
                Ok(action)
            );
        }
        assert_eq!(parse("确认提交，说完了卡巴斯基", true), Ok(Action::Confirm));
        for raw in ["控制提交，完毕", "控制提交，完毕卡巴斯基，等等", "卡巴斯基"]
        {
            assert!(parse(raw, true).is_err())
        }
        assert!(matches!(
            parse("不要控制提交，完毕卡巴斯基", true),
            Ok(Action::Text(_))
        ));
    }
    #[test]
    #[ignore = "requires the public keyword model"]
    fn bundled_voice_model_ignores_the_ordinary_settings_sample() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/settings-sample.wav");
        let mut pcm = crate::audio::reference::read(&path).unwrap();
        assert!(pcm.len() > RATE);
        pcm.extend([0; RATE]);
        for ending in [false, true] {
            let mut detector = Detector::load(ending).unwrap();
            assert!(!pcm.chunks(1040).any(|chunk| detector.feed(chunk).is_some()));
        }
    }

    #[test]
    #[ignore = "requires local model and SPEAKY_SAMPLES PCM directory"]
    fn replay() {
        for seconds in [0, 3, 4, 17] {
            let mut d = Detector::load(false).unwrap();
            for (i, expected) in [
                (8, Signal::Stop),
                (9, Signal::Stop),
                (10, Signal::Cancel),
                (13, Signal::Stop),
                (14, Signal::Stop),
                (0, Signal::Cancel),
            ] {
                let data = std::fs::read(format!(
                    "{}/0-170-{i}.pcm",
                    std::env::var("SPEAKY_SAMPLES").unwrap()
                ))
                .unwrap();
                let mut audio = vec![0; RATE * seconds];
                audio.extend(
                    data.chunks_exact(2)
                        .map(|c| i16::from_le_bytes([c[0], c[1]])),
                );
                audio.extend(vec![0; RATE * 7]);
                let mut chunks = audio.chunks(1040);
                let (word, prefix) = chunks.by_ref().find_map(|c| d.feed(c)).expect("wake");
                println!("{i}: {word}, {} samples", prefix.len());
                assert_eq!(word, WAKE);
                assert!(!prefix.is_empty() && prefix.len() < RATE * 2);
                let mut config = Config::default();
                config.engine.current = "local".into();
                let mut turn = Turn::new(Detector::load(true).unwrap(), config, prefix.len());
                assert_eq!(
                    chunks
                        .map(|c| turn.detect(c))
                        .find(|s| *s != Signal::Continue),
                    Some(expected)
                );
                d = Detector::load(false).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "local-only replay of a user-supplied 16 kHz mono S16LE wake sample"]
    fn office_wake() {
        let expected: f32 = std::env::var("SPEAKY_WAKE_SECONDS")
            .unwrap()
            .parse()
            .unwrap();
        let data = std::fs::read(std::env::var("SPEAKY_WAKE_SAMPLE").unwrap()).unwrap();
        let mut detector = Detector::load(false).unwrap();
        let mut end = Detector::load(true).unwrap();
        if crate::speaker::enrolled() {
            let device = std::env::var("SPEAKY_TEST_MIC").ok();
            for d in [&mut detector, &mut end] {
                let verifier = crate::speaker::Verifier::for_device(device.as_deref()).unwrap();
                if device.is_some() {
                    assert!(verifier.calibrated);
                }
                d.verifier = Some(verifier);
            }
        }
        let mut hits = 0;
        let mut stops = 0;
        for scale in [1.0, 0.5, 0.25] {
            for offset in (0..2560).step_by(320) {
                let mut audio = vec![0; offset];
                audio.extend(
                    data.chunks_exact(2)
                        .map(|c| (i16::from_le_bytes([c[0], c[1]]) as f32 * scale) as i16),
                );
                for d in [&mut detector, &mut end] {
                    d.stream = d.model.create_stream();
                    d.tail.clear();
                    if let Some(v) = &mut d.verifier {
                        v.clear();
                    }
                    d.peak = 0.;
                }
                let mut frames = audio.chunks(1040).enumerate();
                let time =
                    |n: usize| ((n + 1) * 1040) as f32 / RATE as f32 - offset as f32 / RATE as f32;
                let start = frames
                    .by_ref()
                    .find_map(|(n, c)| detector.feed(c).map(|_| time(n)));
                let stop = frames.find_map(|(n, c)| {
                    end.feed(c)
                        .filter(|_| end.verified())
                        .map(|(word, _)| (word, time(n)))
                });
                println!("gain {scale} phase {offset}: {start:?} {stop:?}");
                if start.is_some_and(|t| (t - expected).abs() < 0.55) {
                    hits += 1;
                    if stop.is_some_and(|(word, t)| {
                        matches!(word.as_str(), WAKE | "完毕卡巴斯基") && t > expected + 1.0
                    }) {
                        stops += 1
                    }
                }
            }
        }
        println!("wake {hits}/24 stop {stops}/24");
        assert!(hits >= 22 && stops >= 20)
    }

    #[test]
    #[ignore = "requires a local speaker profile and synthetic wake samples"]
    fn impostor_replay() {
        let mut d = Detector::load(false).unwrap();
        d.verifier = Some(crate::speaker::Verifier::load().unwrap());
        let mut candidates = 0;
        for entry in std::fs::read_dir(std::env::var("SPEAKY_SAMPLES").unwrap()).unwrap() {
            let path = entry.unwrap().path();
            if !path.to_string_lossy().ends_with("-0.pcm") {
                continue;
            }
            let mut audio: Vec<_> = std::fs::read(path)
                .unwrap()
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            audio.extend(vec![0; RATE]);
            d.stream = d.model.create_stream();
            d.verifier.as_mut().unwrap().clear();
            assert!(!audio.chunks(1040).any(|c| d.feed(c).is_some()));
            candidates += 1;
        }
        assert!(candidates >= 8);
    }

    #[cfg(feature = "local-packs")]
    #[test]
    #[ignore = "requires synthetic wake fixtures, a local Whisper Base pack and an isolated directory"]
    fn local_pack_replay() {
        let samples = PathBuf::from(std::env::var_os("SPEAKY_SAMPLES").unwrap());
        assert_eq!(Config::config_dir(), samples);
        assert!(!samples.join("config.yaml").exists());
        let mut config = Config::default();
        config.engine.current = "local".into();
        config.engine.local_pack = Some("whisper-base-managed".into());
        config.core.asr.language = "zh".into();
        config.llm.enabled = false;
        for i in [13, 14] {
            let data = std::fs::read(samples.join(format!("0-170-{i}.pcm"))).unwrap();
            let mut audio: Vec<_> = data
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            audio.extend([0; 2 * RATE]);
            let mut chunks = audio.chunks(1040);
            let mut wake = Detector::load(false).unwrap();
            let (word, prefix) = chunks.by_ref().find_map(|c| wake.feed(c)).unwrap();
            assert_eq!(word, WAKE);
            let recorder = AudioRecorder::new(None, 1.).unwrap();
            recorder.promote(&prefix);
            let mut turn = Turn::new(Detector::load(true).unwrap(), config.clone(), prefix.len());
            assert!(!turn.live());
            let result = chunks.find_map(|chunk| {
                recorder.simulate_input(chunk);
                let signal = turn.tick(&recorder).unwrap();
                (signal != Signal::Continue).then_some(signal)
            });
            assert_eq!(result, Some(Signal::Stop));
            let path = crate::drafts::new_path();
            crate::drafts::save(&path, &recorder.wav_snapshot()).unwrap();
            let (action, _) = turn.finish(&path).unwrap();
            let Action::Text(text) = action else {
                panic!("expected dictation")
            };
            assert!(!text.is_empty());
            assert!(!WAKE_FORMS.iter().any(|word| text.contains(word)));
            assert!(path.is_file());
            println!("Local synthetic sample {i}: {text}");
        }
        crate::model_packs::release().unwrap();
    }

    #[test]
    #[ignore = "requires synthetic PCM fixtures, isolated config and configured Volcengine access"]
    fn cloud_replay() {
        let config = Config::load().unwrap();
        assert_eq!(config.engine.current, "volc_bigmodel");
        for (i, expected) in [
            (8, "帮我检查一下最近三天的提交，先不要修改代码"),
            (9, "打开浏览器"),
            (10, ""),
            (11, "控制提交"),
            (12, "确认提交"),
            (18, "帮我打开浏览器"),
        ] {
            let mut d = Detector::load(false).unwrap();
            let data = std::fs::read(format!(
                "{}/0-170-{i}.pcm",
                std::env::var("SPEAKY_SAMPLES").unwrap()
            ))
            .unwrap();
            let mut audio = vec![0; RATE * 4];
            audio.extend(
                data.chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]])),
            );
            audio.extend(vec![0; RATE * 2]);
            let mut chunks = audio.chunks(1040);
            let (word, prefix) = chunks.by_ref().find_map(|c| d.feed(c)).unwrap();
            assert_eq!(word, WAKE);
            let mic = AudioRecorder::new(None, 1.).unwrap();
            mic.promote(&prefix);
            let mut turn = Turn::new(Detector::load(true).unwrap(), config.clone(), prefix.len());
            let mut signal = Signal::Continue;
            for chunk in chunks {
                mic.simulate_input(chunk);
                signal = turn.tick(&mic).unwrap();
                if signal != Signal::Continue {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(65));
            }
            let path = crate::drafts::new_path();
            crate::drafts::save(&path, &mic.wav_snapshot()).unwrap();
            if i == 10 {
                assert_eq!(signal, Signal::Cancel);
                continue;
            }
            assert_eq!(signal, Signal::Stop);
            let (action, _) = turn.finish(&path).unwrap();
            assert_eq!(
                action,
                match i {
                    11 => Action::Submit,
                    12 => Action::Confirm,
                    _ => Action::Text(expected.into()),
                }
            );
        }
    }
}

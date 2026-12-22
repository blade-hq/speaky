//! Local speaker matching for short wake and end phrases. This is a noise
//! filter, not authentication: a recording of the speaker may also match.
use crate::{config::Config, drafts};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use std::{collections::VecDeque, path::PathBuf};

mod calibration;
mod recording;
pub use calibration::{calibrate, check, is_calibrated, reset_calibration};
pub use recording::RecordingTask;

const RATE: usize = 16000;
const WINDOW: usize = RATE * 14 / 10;
const THRESHOLD: f32 = 0.35;
const DIM: usize = 192;

fn profile_path() -> PathBuf {
    Config::config_dir().join("speaker/campplus-v1.json")
}
pub fn enrolled() -> bool {
    profile_path().exists()
}
pub fn forget() -> Result<(), String> {
    calibration::clear()?;
    std::fs::remove_file(profile_path()).map_err(|e| e.to_string())
}
fn model() -> Result<SpeakerEmbeddingExtractor, String> {
    let path = Config::voice_model("speaker/campplus.onnx");
    if !path.is_file() {
        return Err("缺少本地声纹模型，请重新运行声纹登记脚本。".into());
    }
    SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
        model: Some(path.to_string_lossy().into_owned()),
        ..Default::default()
    })
    .filter(|m| m.dim() == DIM as i32)
    .ok_or("声纹模型加载失败".into())
}
fn normalize(mut v: Vec<f32>) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if v.len() != DIM || !norm.is_finite() || norm < 1e-6 {
        return None;
    }
    v.iter_mut().for_each(|x| *x /= norm);
    Some(v)
}
fn dot(x: &[f32], y: &[f32]) -> f32 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}
fn embed(m: &SpeakerEmbeddingExtractor, pcm: &[i16]) -> Option<Vec<f32>> {
    if pcm.len() < RATE / 2 {
        return None;
    }
    let signal: Vec<_> = pcm.iter().map(|&x| x as f32 / 32768.).collect();
    let stream = m.create_stream()?;
    stream.accept_waveform(RATE as i32, &signal);
    stream.input_finished();
    if !m.is_ready(&stream) {
        return None;
    }
    normalize(m.compute(&stream)?)
}
fn average(rows: &[Vec<f32>]) -> Option<Vec<f32>> {
    let mut sum = vec![0.; DIM];
    for r in rows {
        for (x, y) in sum.iter_mut().zip(r) {
            *x += y;
        }
    }
    normalize(sum)
}
pub fn available() -> bool {
    Config::voice_model("speaker/campplus.onnx").is_file()
}

// Estimate the floor of each clip from its quietest 10%. Fixed amplitude
// cutoffs reject otherwise usable far-field speech. This gate only chooses
// reference/test audio. Neither speaker acceptance threshold changes.
fn speech_frames(c: &[i16]) -> usize {
    let mut levels: Vec<_> = c
        .chunks_exact(320)
        .map(|b| b.iter().map(|x| x.unsigned_abs() as usize).sum::<usize>())
        .collect();
    if levels.is_empty() {
        return 0;
    }
    levels.sort_unstable();
    let floor = (levels[levels.len() / 10] * 8 / 5).max(320 * 8);
    levels.iter().filter(|&&level| level > floor).count()
}

fn extract(pcm: &[i16], anchor: Option<&[f32]>) -> Result<(Vec<f32>, usize), String> {
    let m = model()?;
    let mut rows: Vec<_> = pcm
        .chunks_exact(4 * RATE)
        .filter(|c| speech_frames(c) >= 80)
        .filter_map(|c| embed(&m, c))
        .collect();
    let initial = rows.len();
    let center = average(&rows).ok_or("没有可用语音")?;
    rows.retain(|r| dot(r, &center) >= 0.50 && anchor.is_none_or(|a| dot(a, r) >= THRESHOLD));
    if rows.len() < 5 || rows.len() * 4 < initial * 3 {
        return Err("有效且一致的语音不足，请录制约 30 秒清晰的单人语音。".into());
    }
    Ok((average(&rows).ok_or("无法提取稳定声纹")?, rows.len()))
}

/// Store only one normalized centroid. Never rewrite the master on calibration.
pub fn enroll(pcm: &[i16]) -> Result<usize, String> {
    let (reference, count) = extract(pcm, None)?;
    drafts::write_atomically(
        &profile_path(),
        &serde_json::to_vec(&reference).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    calibration::clear()?;
    Ok(count)
}

pub(crate) struct Verifier {
    extractor: SpeakerEmbeddingExtractor,
    reference: Vec<f32>,
    pub(crate) calibrated: bool,
    samples: VecDeque<i16>,
}
impl Verifier {
    #[cfg(test)]
    pub(crate) fn load() -> Result<Self, String> {
        Self::for_device(None)
    }
    pub(crate) fn for_device(device: Option<&str>) -> Result<Self, String> {
        let (reference, calibrated) = calibration::reference(device)?;
        Ok(Self {
            extractor: model()?,
            reference,
            calibrated,
            samples: VecDeque::with_capacity(WINDOW),
        })
    }
    pub(crate) fn push(&mut self, pcm: &[i16]) {
        let tail = &pcm[pcm.len().saturating_sub(WINDOW)..];
        self.samples
            .drain(..(self.samples.len() + tail.len()).saturating_sub(WINDOW));
        self.samples.extend(tail);
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn similarity(&self, pcm: &[i16]) -> Option<f32> {
        let tail = &pcm[pcm.len().saturating_sub(WINDOW)..];
        embed(&self.extractor, tail).map(|v| dot(&v, &self.reference))
    }
    pub(crate) fn matches(&mut self, strict: bool) -> bool {
        // With separation enabled, leave ambiguous mixed clips for the per-track check.
        let threshold = if strict { 0.52 } else { THRESHOLD };
        embed(&self.extractor, self.samples.make_contiguous())
            .is_some_and(|x| dot(&x, &self.reference) >= threshold)
    }
    pub(crate) fn clear(&mut self) {
        self.samples.clear()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    // Cargo's test executable can live outside the application directory.
    // Windows may then prefer its system ONNX Runtime over an entry in PATH.
    #[cfg(windows)]
    #[test]
    #[ignore = "reports the native inference libraries loaded by a Windows test process"]
    fn windows_voice_runtime_paths() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

        let exe = std::env::current_exe().unwrap();
        for name in ["sherpa-onnx-c-api.dll", "onnxruntime.dll"] {
            let key: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let mut path = vec![0_u16; 32768];
            // SAFETY: the NUL-terminated module name and output buffer live
            // across the calls. GetModuleHandleW returns a borrowed handle.
            let len = unsafe {
                let module = GetModuleHandleW(key.as_ptr());
                assert!(!module.is_null(), "{name} not loaded");
                GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32)
            } as usize;
            assert!(len > 0 && len < path.len());
            let actual = PathBuf::from(OsString::from_wide(&path[..len]));
            eprintln!("Loaded {}", actual.display());
            let bundled = exe.with_file_name(name);
            if bundled.is_file() {
                assert_eq!(
                    actual.canonicalize().unwrap(),
                    bundled.canonicalize().unwrap()
                );
            }
        }
    }

    #[test]
    #[ignore = "requires the public CAM++ model"]
    fn bundled_voice_model_extracts_a_normalized_embedding() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/settings-sample.wav");
        let pcm = crate::audio::reference::read(&path).unwrap();
        let embedding = embed(&model().unwrap(), &pcm).unwrap();
        assert_eq!(embedding.len(), DIM);
        assert!((dot(&embedding, &embedding) - 1.).abs() < 1e-4);
    }

    #[test]
    fn quiet_speech_can_qualify_but_stationary_sound_and_clicks_do_not() {
        let mut x = vec![51; 4 * RATE];
        assert_eq!(speech_frames(&x), 0);
        x.fill(12);
        x[0] = i16::MAX;
        assert_eq!(speech_frames(&x), 1);
        x[RATE..3 * RATE].fill(25);
        assert!(speech_frames(&x) >= 100);
        assert_eq!(speech_frames(&[]), 0);
    }
    #[test]
    fn rejects_invalid_and_mismatched_profiles() {
        assert!(normalize(vec![0.; DIM]).is_none());
        assert!(normalize(vec![1.; DIM - 1]).is_none());
        assert!(normalize(vec![f32::NAN; DIM]).is_none());
        let a = normalize(vec![2.; DIM]).unwrap();
        assert!((dot(&a, &a) - 1.).abs() < 1e-4);
        assert!(dot(&a, &normalize(vec![-1.; DIM]).unwrap()) < THRESHOLD);
    }
}

//! Local speaker matching for short wake and end phrases. This is a noise
//! filter, not authentication: a recording of the speaker may also match.
use crate::{config::Config, drafts};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use std::{collections::VecDeque, path::PathBuf};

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
    std::fs::remove_file(profile_path()).map_err(|e| e.to_string())
}
fn model() -> Result<SpeakerEmbeddingExtractor, String> {
    let path = Config::config_dir().join("speaker/campplus.onnx");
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
/// Use non-silent four-second windows. Store one centroid, never the source audio.
pub fn enroll(pcm: &[i16]) -> Result<usize, String> {
    let m = model()?;
    let mut rows: Vec<_> = pcm
        .chunks_exact(4 * RATE)
        .filter(|c| {
            c.chunks_exact(320)
                .filter(|b| b.iter().map(|x| x.unsigned_abs() as usize).sum::<usize>() > 320 * 40)
                .count()
                >= 80
        })
        .filter_map(|c| embed(&m, c))
        .collect();
    let center = average(&rows).ok_or("没有可用语音")?;
    rows.retain(|r| dot(r, &center) >= 0.50);
    if rows.len() < 5 {
        return Err("有效样本不足，请录制至少 20 秒清晰的单人语音。".into());
    }
    let reference = average(&rows).ok_or("无法提取稳定声纹")?;
    drafts::write_atomically(
        &profile_path(),
        &serde_json::to_vec(&reference).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(rows.len())
}

pub(crate) struct Verifier {
    extractor: SpeakerEmbeddingExtractor,
    reference: Vec<f32>,
    samples: VecDeque<i16>,
}
impl Verifier {
    pub(crate) fn load() -> Result<Self, String> {
        let bytes = std::fs::read(profile_path()).map_err(|_| "无法读取本地声纹，已暂停监听")?;
        let reference = serde_json::from_slice(&bytes)
            .ok()
            .and_then(normalize)
            .ok_or("声纹数据无效，请重新登记")?;
        Ok(Self {
            extractor: model()?,
            reference,
            samples: VecDeque::with_capacity(WINDOW),
        })
    }
    pub(crate) fn push(&mut self, pcm: &[i16]) {
        let tail = &pcm[pcm.len().saturating_sub(WINDOW)..];
        self.samples
            .drain(..(self.samples.len() + tail.len()).saturating_sub(WINDOW));
        self.samples.extend(tail);
    }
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

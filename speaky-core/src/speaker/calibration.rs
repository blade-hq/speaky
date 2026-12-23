//! Supplemental references are bound to both a device name and the exact
//! enrollment which accepted them. Never learn from ambient audio.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Default, Serialize, Deserialize)]
struct Microphones {
    enrollment: String,
    devices: BTreeMap<String, Vec<f32>>,
}

fn path() -> PathBuf {
    profile_path().with_file_name("campplus-microphones-v1.json")
}

fn device_key(device: &str) -> Result<String, String> {
    let device = device.trim();
    if device.is_empty() {
        return Err("无法识别实际录音设备，未改动校准。".into());
    }
    // Do not store user-defined device names in a biometric file.
    Ok(format!("{:x}", Sha256::digest(device.as_bytes())))
}

fn load(enrollment: &str) -> Result<Microphones, String> {
    let empty = || Microphones {
        enrollment: enrollment.to_owned(),
        ..Default::default()
    };
    let bytes = match std::fs::read(path()) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty()),
        Err(e) => return Err(e.to_string()),
    };
    let saved: Microphones =
        serde_json::from_slice(&bytes).map_err(|_| "麦克风校准文件损坏，请清除校准后重试。")?;
    Ok(if saved.enrollment == enrollment {
        saved
    } else {
        empty()
    })
}

fn store(saved: &Microphones) -> Result<(), String> {
    if saved.devices.is_empty() {
        return clear();
    }
    let data = serde_json::to_vec(saved).map_err(|e| e.to_string())?;
    drafts::write_atomically(&path(), &data).map_err(|e| e.to_string())
}

pub(super) fn clear() -> Result<(), String> {
    match std::fs::remove_file(path()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn primary() -> Result<(String, Vec<f32>), String> {
    let bytes = std::fs::read(profile_path()).map_err(|_| "无法读取本地声纹，请先登记。")?;
    let master = serde_json::from_slice(&bytes)
        .ok()
        .and_then(normalize)
        .ok_or("声纹数据无效，请重新登记")?;
    Ok((format!("{:x}", Sha256::digest(&bytes)), master))
}

fn blend(master: &[f32], extra: Vec<f32>) -> Option<Vec<f32>> {
    let extra = normalize(extra)?;
    if dot(master, &extra) < 0.50 {
        return None;
    }
    normalize(
        master
            .iter()
            .zip(extra)
            .map(|(a, b)| 0.55 * a + 0.45 * b)
            .collect(),
    )
}

pub(super) fn reference(device: Option<&str>) -> Result<(Vec<f32>, bool), String> {
    let (id, master) = primary()?;
    let adjusted = device
        .and_then(|name| device_key(name).ok())
        .and_then(|key| load(&id).ok()?.devices.remove(&key))
        .and_then(|extra| blend(&master, extra));
    Ok(match adjusted {
        Some(v) => (v, true),
        None => (master, false),
    })
}

/// Only call for an explicit calibration recording from the selected input.
pub fn calibrate(device: &str, pcm: &[i16]) -> Result<usize, String> {
    let key = device_key(device)?;
    let (id, master) = primary()?;
    let (extra, count) = extract(pcm, Some(&master))?;
    if blend(&master, extra.clone()).is_none() {
        return Err("与原声纹差异过大，未更新。请在安静环境用自然音量重试。".into());
    }
    let mut saved = load(&id)?;
    if primary()?.0 != id {
        return Err("录音期间声纹已变更，请重新校准。".into());
    }
    saved.devices.insert(key, extra);
    store(&saved)?;
    Ok(count)
}

pub fn is_calibrated(device: &str) -> bool {
    matches!(reference(Some(device)), Ok((_, true)))
}

pub fn reset_calibration(device: &str) -> Result<(), String> {
    let (id, _) = primary()?;
    let mut saved = load(&id)?;
    if saved.devices.remove(&device_key(device)?).is_none() {
        return Err("此麦克风没有校准记录。".into());
    }
    store(&saved)
}

/// Short windows model the duration of one wake word. Scores are cosine
/// similarities, not probabilities. Never adapt the profile on a test.
pub fn check(device: Option<&str>, pcm: &[i16]) -> Result<(f32, f32), String> {
    let m = model()?;
    let (_, master) = primary()?;
    let (active, _) = reference(device)?;
    let samples: Vec<_> = pcm
        .chunks_exact(WINDOW)
        .filter(|c| speech_frames(c) >= 18)
        .filter_map(|c| embed(&m, c))
        .collect();
    if samples.len() < 2 {
        return Err("有效语音不足。请用平时的音量连续说话 6 秒再测试。".into());
    }
    let score = |reference: &[f32]| {
        let mut values: Vec<_> = samples.iter().map(|x| dot(x, reference)).collect();
        values.sort_by(f32::total_cmp);
        (values[(values.len() - 1) / 2] + values[values.len() / 2]) * 0.5
    };
    Ok((score(&master), score(&active)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calibration_is_anchored_and_device_specific() {
        let mut a = vec![0.; DIM];
        a[0] = 1.;
        let mut b = vec![0.; DIM];
        b[1] = 1.;
        assert!(blend(&a, b.clone()).is_none());
        assert!(blend(&a, vec![0.; DIM]).is_none());
        b[0] = 0.6;
        b[1] = 0.8;
        let mixed = blend(&a, b.clone()).unwrap();
        assert!(dot(&mixed, &a) > dot(&mixed, &b));
        assert!(dot(&mixed, &b) > dot(&a, &b));
        assert!((dot(&mixed, &mixed) - 1.).abs() < 1e-5);
        assert!(device_key("  ").is_err());
        assert_ne!(device_key("内置"), device_key("耳机"));
        assert_eq!(device_key(" 内置 "), device_key("内置"));
    }
}

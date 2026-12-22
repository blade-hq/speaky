//! Explicit recordings only. This path never creates an ASR or network client.
use super::*;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum RecordingTask {
    Enroll,
    Calibrate,
    Test,
}
impl RecordingTask {
    pub fn seconds(self) -> usize {
        match self {
            Self::Test => 8,
            _ => 32,
        }
    }

    pub fn run(self, device: Option<&str>, wav: &[u8]) -> Result<String, String> {
        let pcm = crate::audio::AudioRecorder::recorded_frames(wav)?;
        match self {
            Self::Enroll => {
                if enrolled() {
                    return Err("已登记过声纹，原声纹保持不变。".into());
                }
                let count = enroll(&pcm)?;
                Ok(format!("本机声纹已登记，采用了 {} 秒录音。", count * 4))
            }
            Self::Calibrate => {
                let name = device.ok_or("无法确定实际使用的麦克风，未校准。")?;
                let count = calibrate(name, &pcm)?;
                Ok(format!(
                    "已为「{name}」校准，采用了 {} 秒录音。原声纹保持不变。",
                    count * 4
                ))
            }
            Self::Test => {
                let (original, current) = check(device, &pcm)?;
                let message = if current >= 0.52 {
                    "匹配清晰"
                } else if current >= THRESHOLD {
                    "匹配偏弱，请检查距离和底噪"
                } else {
                    "匹配较弱，请检查输入设备或校准"
                };
                let name = device.unwrap_or("当前设备");
                Ok(format!(
                    "「{name}」{message}。相似度 {current:.2}，原声纹 {original:.2}。"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_invalid_recording_never_starts_inference() {
        for task in [
            RecordingTask::Enroll,
            RecordingTask::Test,
            RecordingTask::Calibrate,
        ] {
            assert!(task.run(Some("mic"), b"not a wave file").is_err());
        }
    }

    #[test]
    #[ignore = "needs isolated test config, local CAM++ and four explicitly supplied WAVs"]
    fn profile_recording_round_trip() {
        let root = PathBuf::from(std::env::var_os("SPEAKY_PROFILE_TEST_DIR").unwrap());
        assert_eq!(Config::config_dir(), root);
        assert!(!enrolled());
        let audio = |file: &str| std::fs::read(root.join(file)).unwrap();
        let mic = Some("test mic");
        let sample = audio("enroll.wav");
        RecordingTask::Enroll.run(mic, &sample).unwrap();
        let original = std::fs::read(profile_path()).unwrap();
        assert!(RecordingTask::Enroll.run(mic, &sample).is_err());
        let other = audio("other.wav");
        assert!(RecordingTask::Calibrate.run(mic, &other).is_err());
        assert!(!is_calibrated("test mic"));
        let room = audio("room.wav");
        RecordingTask::Calibrate.run(mic, &room).unwrap();
        assert!(Verifier::for_device(mic).unwrap().calibrated);
        assert!(!Verifier::for_device(Some("other")).unwrap().calibrated);
        println!(
            "{}",
            RecordingTask::Test.run(mic, &audio("test.wav")).unwrap()
        );
        reset_calibration("test mic").unwrap();
        assert!(!is_calibrated("test mic"));
        assert_eq!(std::fs::read(profile_path()).unwrap(), original);
    }
}

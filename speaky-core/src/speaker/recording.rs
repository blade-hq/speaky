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
        let score = self.process(device, &pcm)?;
        if self != Self::Test {
            return Ok(score);
        }
        let keyword = crate::hands_free::test_wake(device, &pcm)
            .map(str::to_owned)
            .unwrap_or_else(|error| format!("未能测试唤醒。{error}"));
        Ok(format!("{keyword} {score}"))
    }

    /// Imported audio has no reliable device identity. Only the primary
    /// reference is tested, and no microphone calibration can be created.
    pub fn run_file(self, path: &std::path::Path) -> Result<String, String> {
        if self == Self::Calibrate {
            return Err("请用当前麦克风录制校准语音。".into());
        }
        if self == Self::Enroll && enrolled() {
            return Err("已登记过声纹，原声纹保持不变。".into());
        }
        let pcm = crate::audio::reference::read(path)?;
        self.process(None, &pcm)
    }

    fn process(self, device: Option<&str>, pcm: &[i16]) -> Result<String, String> {
        match self {
            Self::Enroll => {
                if enrolled() {
                    return Err("已登记过声纹，原声纹保持不变。".into());
                }
                let count = enroll(pcm)?;
                Ok(format!("本机声纹已登记，采用了 {} 秒录音。", count * 4))
            }
            Self::Calibrate => {
                let name = device.ok_or("无法确定实际使用的麦克风，未校准。")?;
                let count = calibrate(name, pcm)?;
                Ok(format!(
                    "已为「{name}」校准，采用了 {} 秒录音。原声纹保持不变。",
                    count * 4
                ))
            }
            Self::Test => {
                let (original, current) = check(device, pcm)?;
                if let Some(name) = device {
                    // A guest can say a boundary word even when most of the
                    // recording matches. Label the aggregate separately.
                    let prior = if is_calibrated(name) {
                        format!("，校准前 {original:.2}")
                    } else {
                        String::new()
                    };
                    return Ok(format!("「{name}」整段声纹相似度 {current:.2}{prior}。"));
                }
                let message = if current >= 0.52 {
                    "整段声纹匹配清晰"
                } else if current >= THRESHOLD {
                    "整段声纹匹配偏弱，请检查距离和底噪"
                } else {
                    "整段声纹匹配较弱，请检查输入设备或校准"
                };
                Ok(format!("{message}。与原声纹的相似度为 {original:.2}。"))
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
    fn file_selection_cannot_calibrate_the_current_mic() {
        let result = RecordingTask::Calibrate.run_file(std::path::Path::new("does-not-exist"));
        assert_eq!(result.unwrap_err(), "请用当前麦克风录制校准语音。");
    }

    #[test]
    #[ignore = "run scripts/test-hands-free.sh with local wake and speaker models installed"]
    fn microphone_check_replay() {
        let root = PathBuf::from(std::env::var_os("SPEAKY_PROFILE_TEST_DIR").unwrap());
        assert_eq!(Config::config_dir(), root);
        assert!(!enrolled());
        let audio = |name: &str| std::fs::read(root.join(name)).unwrap();
        let mic = Some("test mic");
        RecordingTask::Enroll
            .run(mic, &audio("reference.wav"))
            .unwrap();
        let saved = std::fs::read(profile_path()).unwrap();
        for (file, expected) in [
            ("both.wav", "普通唤醒和结束均通过"),
            ("speech.wav", "未检测到唤醒词"),
            ("first.wav", "唤醒通过，未检测到第二次"),
        ] {
            let result = RecordingTask::Test.run(mic, &audio(file)).unwrap();
            assert!(result.starts_with(expected), "{file} {result}");
        }
        assert_eq!(saved, std::fs::read(profile_path()).unwrap());
        assert!(!is_calibrated("test mic"));
        assert!(drafts::list().is_empty());
    }

    #[test]
    #[ignore = "requires isolated config, CAM++ and explicitly selected reference and test audio"]
    fn file_enrollment_round_trip() {
        let root = PathBuf::from(std::env::var_os("SPEAKY_PROFILE_TEST_DIR").unwrap());
        assert_eq!(Config::config_dir(), root);
        assert!(!enrolled());
        let first = PathBuf::from(std::env::var_os("SPEAKY_PROFILE_REFERENCE").unwrap());
        let second = PathBuf::from(std::env::var_os("SPEAKY_PROFILE_CHECK").unwrap());
        println!("{}", RecordingTask::Enroll.run_file(&first).unwrap());
        let reference = std::fs::read(profile_path()).unwrap();
        let saved: Vec<f32> = serde_json::from_slice(&reference).unwrap();
        assert_eq!(saved.len(), DIM);
        assert!((dot(&saved, &saved) - 1.0).abs() < 1e-4);
        assert!(RecordingTask::Enroll.run_file(&second).is_err());
        println!("{}", RecordingTask::Test.run_file(&second).unwrap());
        assert_eq!(reference, std::fs::read(profile_path()).unwrap());
        assert!(drafts::list().is_empty());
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

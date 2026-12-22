#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
fn main() -> Result<(), String> {
    use speaky_core::speaker;
    use std::io::Read;
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let device = args.next();
    let mic = || device.as_deref().ok_or("请指定麦克风名称。");
    let load = || -> Result<Vec<i16>, String> {
        let mut data = Vec::new();
        std::io::stdin()
            .take(16000 * 2 * 180)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() % 2 != 0 {
            return Err("音频数据不完整。".into());
        }
        Ok(data
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect())
    };
    match cmd.as_str() {
        "forget" => speaker::forget(),
        "devices" => {
            for (_, name) in speaky_core::audio::AudioRecorder::get_devices() {
                let tag = if speaker::is_calibrated(&name) {
                    "（已校准）"
                } else {
                    ""
                };
                println!("{name}{tag}");
            }
            Ok(())
        }
        "enroll" => {
            let count = speaker::enroll(&load()?)?;
            println!("本机已登记声纹，使用了 {count} 个 4 秒片段。");
            Ok(())
        }
        "calibrate" => {
            let count = speaker::calibrate(mic()?, &load()?)?;
            println!("已校准，使用了 {count} 个 4 秒片段。");
            Ok(())
        }
        "check" => {
            let (original, active) = speaker::check(device.as_deref(), &load()?)?;
            println!("原声纹 {original:.3}，当前 {active:.3}");
            Ok(())
        }
        "reset" => speaker::reset_calibration(mic()?),
        _ => Err("expected devices, enroll, calibrate, check, reset or forget".into()),
    }
}
#[cfg(not(any(target_os = "macos", all(windows, feature = "windows-hands-free"))))]
fn main() {
    eprintln!("This build does not include speaker verification.");
    std::process::exit(2);
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), String> {
    use speaky_core::speaker;
    use std::io::Read;
    match std::env::args().nth(1).as_deref() {
        Some("forget") => speaker::forget(),
        Some("enroll") => {
            let mut data = Vec::new();
            std::io::stdin()
                .take(16000 * 2 * 180)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            let pcm: Vec<i16> = data
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]]))
                .collect();
            let count = speaker::enroll(&pcm)?;
            println!("本机已登记声纹，使用了 {count} 个 4 秒片段。");
            Ok(())
        }
        _ => Err("expected enroll or forget".to_owned()),
    }
}
#[cfg(not(target_os = "macos"))]
fn main() {}

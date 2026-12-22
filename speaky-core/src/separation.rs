//! Explicit, offline extraction into a new history item. No ASR or delivery.
use crate::{config::Config, drafts, speaker};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub fn available() -> bool {
    let root = Config::config_dir().join("speaker");
    speaker::enrolled()
        && ["separation/bin/python", "campplus.onnx", "mossformer.onnx"]
            .iter()
            .all(|p| root.join(p).is_file())
}

pub fn accelerated() -> bool {
    available()
        && Config::config_dir()
            .join("speaker/separation/mlx-ready")
            .is_file()
}

pub fn extract(source: &Path) -> Result<PathBuf, String> {
    if !available() {
        return Err("请先登记声纹并安装本地分离模型。".into());
    }
    let root = Config::config_dir().join("speaker");
    let run = |script: &str| {
        Command::new(root.join("separation/bin/python"))
            .args(["-I", "-c", script])
            .arg(source)
            .arg(&root)
            .output()
            .map_err(|e| format!("无法启动本地分离程序，{e}"))
    };
    let cpu = include_str!("separate.py");
    let output = if accelerated() {
        let gpu = run(concat!(
            include_str!("mossformer_mlx.py"),
            "\n",
            include_str!("separate.py")
        ))?;
        // A missing GPU runtime or a Metal error must not disable history extraction.
        if matches!(gpu.status.code(), Some(0 | 3 | 4)) {
            gpu
        } else {
            run(cpu)?
        }
    } else {
        run(cpu)?
    };
    match output.status.code() {
        Some(3) => return Err("未找到能可靠匹配声纹的片段，已保留原声。".into()),
        Some(4) => return Err("请选择至少 1 秒的 16 kHz 单声道录音。".into()),
        Some(0) if valid(&output.stdout) => (),
        _ => return Err("本地人声分离失败，原录音未改动。请检查模型和运行环境。".into()),
    }
    let path = drafts::new_path().with_extension("speaker.wav");
    drafts::save(&path, &output.stdout).map_err(|e| format!("无法保存分离副本，{e}"))?;
    Ok(path)
}
fn valid(wav: &[u8]) -> bool {
    wav.len() > 44
        && wav.starts_with(b"RIFF")
        && &wav[8..16] == b"WAVEfmt "
        && &wav[36..40] == b"data"
        && u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize == wav.len() - 44
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_partial_output() {
        assert!(!valid(b"RIFF"));
        let mut wav = vec![0; 48];
        wav[..4].copy_from_slice(b"RIFF");
        wav[8..16].copy_from_slice(b"WAVEfmt ");
        wav[36..40].copy_from_slice(b"data");
        wav[40] = 4;
        assert!(valid(&wav));
        assert!(!valid(&wav[..47]));
    }
    #[test]
    #[ignore = "requires isolated config with models, enrollment and an explicit local sample"]
    fn local_extraction() {
        let dir = std::env::var("SPEAKY_CONFIG_DIR").unwrap();
        assert_eq!(Config::config_dir(), PathBuf::from(dir));
        let src = PathBuf::from(std::env::var("SPEAKY_MIX").unwrap());
        let raw = std::fs::read(&src).unwrap();
        let copy = extract(&src).unwrap();
        assert_ne!(copy, src);
        assert_eq!(raw, std::fs::read(src).unwrap());
        assert_eq!(drafts::list()[0].path, copy);
        assert!(valid(&std::fs::read(&copy).unwrap()));
        std::fs::remove_file(copy).unwrap();
    }
}

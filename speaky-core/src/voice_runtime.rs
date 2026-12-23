//! Windows can pick System32's ONNX Runtime before a directory in PATH.
//! A mismatched runtime has crashed the native model constructors before
//! they could return an error. Check the actual pair once before inference.
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, sync::OnceLock};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

const SHERPA: &str = "sherpa-onnx-c-api.dll";
const ORT: &str = "onnxruntime.dll";
const REINSTALL: &str = "语音运行库不匹配。请完整解压 Windows 便携包，将 onnxruntime.dll 和 sherpa-onnx-c-api.dll 保留在应用旁，再重启 Speaky。";

fn loaded(name: &str) -> Option<PathBuf> {
    let key: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut path = vec![0_u16; 32768];
    // SAFETY: the terminated name and output buffer live across both calls.
    // Both DLLs are static imports of the voice build. Handles are borrowed.
    let len = unsafe {
        let module = GetModuleHandleW(key.as_ptr());
        if module.is_null() {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32)
    } as usize;
    if len == 0 || len >= path.len() {
        return None;
    }
    PathBuf::from(OsString::from_wide(&path[..len]))
        .canonicalize()
        .ok()
}

pub(crate) fn verify() -> Result<(), String> {
    static CHECKED: OnceLock<bool> = OnceLock::new();
    let same_directory = CHECKED.get_or_init(|| {
        matches!((loaded(SHERPA), loaded(ORT)), (Some(left), Some(right)) if left.parent() == right.parent())
    });
    if *same_directory {
        Ok(())
    } else {
        Err(REINSTALL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "compares native libraries in the Cargo and portable Windows layouts"]
    fn windows_voice_runtime_paths() {
        let exe = std::env::current_exe().unwrap();
        let mut local = true;
        for name in [SHERPA, ORT] {
            let actual = loaded(name).unwrap();
            eprintln!("Loaded {}", actual.display());
            let bundled = exe.with_file_name(name);
            if bundled.is_file() {
                assert_eq!(actual, bundled.canonicalize().unwrap());
            } else {
                local = false;
            }
        }
        if local {
            verify().unwrap();
        } else if loaded(SHERPA).unwrap().parent() != loaded(ORT).unwrap().parent() {
            assert_eq!(verify().unwrap_err(), REINSTALL);
            eprintln!("Blocked the mismatched native pair before model initialization");
        }
    }
}

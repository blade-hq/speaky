use speaky_core::drafts;
use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt, path::PathBuf};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_ENABLESIZING, OFN_EXPLORER,
        OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
};

pub(crate) fn pick_wav(hwnd: HWND) -> Result<Option<PathBuf>, String> {
    choose_path(hwnd, "WAV 音频\0*.wav\0\0", "wav", "", false)
}

pub(crate) fn export_text(hwnd: HWND, text: &str) -> Result<bool, String> {
    let Some(path) = choose_path(hwnd, "文本文件\0*.txt\0\0", "txt", "转写.txt", true)?
    else {
        return Ok(false);
    };
    drafts::write_atomically(&path, text.as_bytes())
        .map_err(|error| format!("导出转写失败：{error}"))?;
    Ok(true)
}

fn choose_path(
    hwnd: HWND,
    filter: &str,
    extension: &str,
    initial_name: &str,
    save: bool,
) -> Result<Option<PathBuf>, String> {
    let filter: Vec<_> = filter.encode_utf16().collect();
    let extension: Vec<_> = extension.encode_utf16().chain([0]).collect();
    let mut filename = vec![0u16; 32_768];
    for (slot, unit) in filename.iter_mut().zip(initial_name.encode_utf16()) {
        *slot = unit;
    }
    let flags = OFN_EXPLORER | OFN_ENABLESIZING | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: filename.as_mut_ptr(),
        nMaxFile: filename.len() as u32,
        Flags: flags
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        lpstrDefExt: extension.as_ptr(),
        ..Default::default()
    };
    // All buffers remain valid while the owned modal dialog is open.
    let selected = unsafe {
        if save {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    };
    if selected == 0 {
        let error = unsafe { CommDlgExtendedError() };
        return if error == 0 {
            Ok(None)
        } else {
            Err(format!("文件选择窗口无法打开（0x{error:04X}）。"))
        };
    }
    let end = filename
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(filename.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&filename[..end]))))
}

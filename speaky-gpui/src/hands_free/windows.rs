//! Windows 10/11 text dictation. Reuse the editor captured by Windows UI
//! Automation at stop. No synthetic Enter or command shortcuts on this path.
use super::*;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSActive, WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK,
};

pub(crate) fn locked() -> bool {
    let mut buffer = std::ptr::null_mut();
    let mut bytes = 0;
    unsafe {
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0
            || buffer.is_null()
        {
            return true;
        }
        let unlocked = if bytes as usize >= std::mem::size_of::<WTSINFOEXW>() {
            let info = &*buffer.cast::<WTSINFOEXW>();
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionState == WTSActive
                && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
        } else {
            false
        };
        WTSFreeMemory(buffer.cast());
        !unlocked
    }
}

impl Voice {
    // Freeze the foreground HWND before the UIA password query. A protected
    // stop must never become a manual clipboard fallback if focus moves later.
    pub(crate) fn capture_stop(&mut self) -> bool {
        let stopped = dictation_target::StopFocus::capture();
        self.target = None;
        if locked() || dictation_target::password_focused() {
            return false;
        }
        self.target = Some(dictation_target::DictationTarget::capture_stopped(
            stopped, None,
        ));
        true
    }
}

impl Speaky {
    pub(crate) fn complete_voice(&mut self, turn: Turn, draft: PathBuf, cx: &mut Context<Self>) {
        let generation = self.voice.generation;
        let target = self.voice.target.take();
        self.transcribing = true;
        self.voice.finishing = true;
        let work = cx.background_spawn(async move {
            let result = turn.finish(&draft);
            (draft, result)
        });
        cx.spawn(async move |entity, cx| {
            let (draft, result) = work.await;
            let delivery = entity.update(cx, |v, cx| {
                v.transcribing = false;
                v.voice.finishing = false;
                v.finalizing_preview.clear();
                v.saved_recording = None;
                cx.notify();
                if generation != v.voice.generation
                    || !v.voice.enabled
                    || target.is_none()
                    || locked()
                    || hotkey::escape_pressed()
                {
                    v.status = "已取消写入，录音已保留。".into();
                    return None;
                }
                match result {
                    Ok((Action::Text(text), notice)) => {
                        v.result = Some((history::Target::Draft(draft), text.clone()));
                        v.status = "正在写入停止时的输入框…".into();
                        v.transcribing = true;
                        Some((text, notice))
                    }
                    Ok((Action::Cancel, _)) => {
                        v.status = "已取消，录音已保留。".into();
                        None
                    }
                    Ok(_) => {
                        v.status = "此 Windows 试用版仅支持听写和取消，未执行控制指令。".into();
                        None
                    }
                    Err(error) => {
                        v.status = error;
                        None
                    }
                }
            });
            let Ok(Some((text, notice))) = delivery else {
                return;
            };
            // UIA may wait on an unresponsive editor. Keep the GPUI thread free.
            let task = cx.background_spawn(async move {
                let result =
                    if locked() || hotkey::escape_pressed() || dictation_target::password_focused()
                    {
                        None
                    } else {
                        Some(
                            target
                                .unwrap_or_else(|| Err("未捕获输入框。".into()))
                                .and_then(|editor| editor.deliver(&text)),
                        )
                    };
                (result, text)
            });
            let (result, text) = task.await;
            let _ = entity.update(cx, |v, cx| {
                v.transcribing = false;
                match result {
                    Some(Ok(())) => v.status = format!("{notice}已输入到停止时的输入框。"),
                    Some(Err(e))
                        if generation == v.voice.generation && v.voice.enabled && !locked() =>
                    {
                        v.clipboard_fallback(&text, cx);
                        v.status = format!("{e} {}", v.status);
                    }
                    _ => v.status = "已停止写入，录音和转写保留在历史中。".into(),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

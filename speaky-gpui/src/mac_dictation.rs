use core_foundation::{
    base::{Boolean, CFRange, CFType, CFTypeID, CFTypeRef, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};
use core_graphics::event::{CGEvent, CGEventFlags};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use objc::{
    class, msg_send,
    runtime::{Object, BOOL, YES},
    sel, sel_impl,
};
use std::{
    borrow::Cow,
    ffi::c_void,
    ptr,
    time::{Duration, Instant},
};

const FOCUS_CHANGED: &str = "输入焦点已改变。";
pub(super) const SECURE: &str = "密码输入框已阻止语音操作。";
const NO_EDITOR: &str = "转写完成时没有找到可编辑的输入框。";
const ACCESSIBILITY: &str = "本次听写时未获辅助功能权限。";
const AX_VALUE_CF_RANGE: u32 = 4;
const AX_VALUE_CG_POINT: u32 = 1;
const AX_VALUE_CG_SIZE: u32 = 2;
const PASTE_FAILED: &str = "无法向原输入框粘贴转写。";

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    fn AXIsProcessTrusted() -> Boolean;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> Boolean;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> Boolean;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout: f32) -> i32;
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
}

const ACCESSIBILITY_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

pub(super) fn has_access() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub(super) fn protected_fallback() -> bool {
    locked()
        || (has_access()
            && frontmost_pid().is_some_and(|pid| {
                pid as u32 != std::process::id() && secure(focused_field(pid).as_ref())
            }))
}

/// Only a user click should ask the system to list this exact build. A
/// previous denial can suppress the system prompt, so always open the pane.
pub(super) fn open_accessibility_settings(cx: &gpui::App) {
    static PROMPT: std::sync::Once = std::sync::Once::new();
    if !has_access() {
        PROMPT.call_once(|| unsafe {
            let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
            let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
            AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef());
        });
    }
    cx.open_url(ACCESSIBILITY_SETTINGS);
}

/// The foreground window's frame uses Quartz coordinates (origin at the top left).
pub(super) fn focused_window_bounds() -> Option<CGRect> {
    if !has_access() {
        return None;
    }
    let window = focused_window(frontmost_pid()?)?;
    let position = attribute(&window, "AXPosition")?;
    let size = attribute(&window, "AXSize")?;
    let mut origin = CGPoint::new(0., 0.);
    let mut dimensions = CGSize::new(0., 0.);
    unsafe {
        if position.type_of() != AXValueGetTypeID()
            || size.type_of() != AXValueGetTypeID()
            || AXValueGetValue(
                position.as_CFTypeRef(),
                AX_VALUE_CG_POINT,
                (&mut origin as *mut CGPoint).cast(),
            ) == 0
            || AXValueGetValue(
                size.as_CFTypeRef(),
                AX_VALUE_CG_SIZE,
                (&mut dimensions as *mut CGSize).cast(),
            ) == 0
        {
            return None;
        }
    }
    (origin.x.is_finite()
        && origin.y.is_finite()
        && dimensions.width.is_finite()
        && dimensions.height.is_finite()
        && dimensions.width > 0.
        && dimensions.height > 0.)
        .then(|| CGRect::new(&origin, &dimensions))
}

pub(super) struct Target {
    pid: i32,
    field: CFType,
    window_scope: bool,
    paste_kind: PasteKind,
}

impl Target {
    // All callers run on GPUI's foreground executor.
    pub(super) fn capture() -> Result<Option<Self>, String> {
        let pid = frontmost_pid().ok_or(NO_EDITOR)?;
        if pid as u32 == std::process::id() {
            return Ok(None);
        }
        if !has_access() {
            return Err(ACCESSIBILITY.into());
        }
        let mut field = focused_field(pid);
        let mut editable = editor(field.as_ref())?;
        if !editable && enable_electron_accessibility(pid) {
            field = focused_field(pid);
            editable = editor(field.as_ref())?;
        }
        let bundle = bundle_id(pid).unwrap_or_default();
        let paste_kind = PasteKind::for_bundle(&bundle);
        if editable {
            return Ok(field.map(|field| Self {
                pid,
                field,
                window_scope: false,
                paste_kind,
            }));
        }

        // Herdr and WeChat can expose just a window, even with their input
        // areas focused. Retain the window's identity for the eventual paste.
        if matches!(bundle.as_str(), "dev.herdr.app" | "com.tencent.xinWeChat") {
            let field = focused_window(pid).ok_or(NO_EDITOR)?;
            return Ok(Some(Self {
                pid,
                field,
                window_scope: true,
                paste_kind,
            }));
        }
        Err(NO_EDITOR.into())
    }

    pub(super) fn require_current(&self) -> Result<(), String> {
        if !has_access() {
            return Err(ACCESSIBILITY.into());
        }
        if frontmost_pid() != Some(self.pid) || locked() {
            return Err(FOCUS_CHANGED.into());
        }
        let field = focused_field(self.pid);
        if secure(field.as_ref()) {
            return Err(SECURE.into());
        }
        let current = if self.window_scope {
            focused_window(self.pid)
        } else {
            field
        };
        if current.is_some_and(|field| field == self.field) {
            Ok(())
        } else {
            Err(FOCUS_CHANGED.into())
        }
    }

    pub(super) fn insert(
        &self,
        text: &str,
        generation: uuid::Uuid,
        cx: &mut gpui::Context<crate::Speaky>,
    ) -> Result<&'static str, String> {
        self.require_current()?;
        let payload = self
            .paste_kind
            .prepare(text)
            .ok_or("转写含换行或控制字符，已阻止自动粘贴到终端。")?;
        let text = payload.as_ref();
        // A successful AX setter can be ignored by custom text editors.
        // Deliver through the editor's regular paste command instead.
        let expected = if self.window_scope {
            None
        } else {
            self.expected_value(text)
        };
        let (key, _, shifted) = speaky_core::hotkey::character_key('v', true)?;
        let source = CGEventSource::new(CGEventSourceStateID::Private).map_err(|_| PASTE_FAILED)?;
        let down =
            CGEvent::new_keyboard_event(source.clone(), key, true).map_err(|_| PASTE_FAILED)?;
        let up = CGEvent::new_keyboard_event(source, key, false).map_err(|_| PASTE_FAILED)?;
        let mut flags = CGEventFlags::CGEventFlagCommand;
        if shifted {
            flags |= CGEventFlags::CGEventFlagShift;
        }
        down.set_flags(flags);
        up.set_flags(flags);
        self.require_current()?;
        let Some(mut clipboard) = Pasteboard::put(text) else {
            let notice = "未能安全使用剪贴板，未粘贴。请从历史复制转写。";
            if let Err(error) = crate::clipboard_notice::notify(cx, notice) {
                log::warn!("clipboard notice: {error}");
            }
            return Ok(notice);
        };
        let current = self.require_current();
        if !clipboard.is_current() {
            return Ok("剪贴板已更新，转写保存在历史中。");
        }
        current?;
        down.post_to_pid(self.pid);
        up.post_to_pid(self.pid);
        let field = self.field.clone();
        let text = text.to_owned();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |entity, cx| {
            let start = Instant::now();
            let mut read = None;
            let mut verdict = loop {
                if locked() {
                    break Verdict::Blocked;
                }
                let observed = expected
                    .as_ref()
                    .and_then(|_| attribute(&field, "AXValue"))
                    .and_then(|value| value.downcast::<CFString>())
                    .map(|s| s.to_string());
                if clipboard.was_read() && read.is_none() {
                    read = Some(Instant::now());
                }
                if let Some(result) = settle(
                    expected.as_ref(),
                    observed.as_deref(),
                    clipboard.is_current(),
                    start.elapsed(),
                    read.map(|t| t.elapsed()),
                ) {
                    break result;
                }
                executor.timer(Duration::from_millis(50)).await;
            };
            if verdict == Verdict::Manual {
                if protected_fallback() {
                    verdict = Verdict::Blocked;
                } else if !clipboard.manual(&text) {
                    verdict = Verdict::Changed;
                }
            }
            drop(clipboard);
            let _ = entity.update(cx, |view, cx| {
                if view.mac_delivery_generation != generation {
                    return;
                }
                view.status = match verdict {
                    Verdict::Confirmed => "已输入到停止时的输入框。".into(),
                    Verdict::Blocked => "锁屏或密码框已阻止复制，转写保留在历史中。".into(),
                    Verdict::Read => {
                        "应用已读取粘贴内容，无法核对正文。转写已保存在历史中。".into()
                    }
                    Verdict::Changed => "剪贴板已更新，已保留新内容。转写结果保存在历史中。".into(),
                    Verdict::Manual => {
                        if let Err(error) = crate::clipboard_notice::copied(cx) {
                            log::warn!("clipboard notice: {error}");
                        }
                        crate::clipboard_notice::MESSAGE.into()
                    }
                };
                cx.notify();
            });
        })
        .detach();
        Ok("正在确认输入结果…")
    }

    fn expected_value(&self, transcript: &str) -> Option<(String, String)> {
        let value = attribute(&self.field, "AXValue")?
            .downcast::<CFString>()?
            .to_string();
        let selection = attribute(&self.field, "AXSelectedTextRange")?;
        let mut range = CFRange {
            location: 0,
            length: 0,
        };
        unsafe {
            if selection.type_of() != AXValueGetTypeID()
                || AXValueGetValue(
                    selection.as_CFTypeRef(),
                    AX_VALUE_CF_RANGE,
                    (&mut range as *mut CFRange).cast(),
                ) == 0
            {
                return None;
            }
        }
        let start = usize::try_from(range.location).ok()?;
        let end = start.checked_add(usize::try_from(range.length).ok()?)?;
        let mut units: Vec<_> = value.encode_utf16().collect();
        if end > units.len() {
            return None;
        }
        units.splice(start..end, transcript.encode_utf16());
        let expected = String::from_utf16(&units).ok()?;
        (expected != value).then_some((value, expected))
    }
}

fn secure(field: Option<&CFType>) -> bool {
    field
        .and_then(|f| attribute(f, "AXSubrole"))
        .and_then(|s| s.downcast::<CFString>())
        .is_some_and(|s| s.to_string() == "AXSecureTextField")
}

fn editor(field: Option<&CFType>) -> Result<bool, String> {
    if secure(field) {
        return Err(SECURE.into());
    }
    let Some(field) = field else { return Ok(false) };
    let flag = |key| {
        attribute(field, key)
            .and_then(|v| v.downcast::<CFBoolean>())
            .map(|b| b == CFBoolean::true_value())
    };
    if flag("AXEnabled") == Some(false) {
        return Err(NO_EDITOR.into());
    }
    if attribute(field, "AXRole")
        .and_then(|v| v.downcast::<CFString>())
        .is_some_and(|s| {
            matches!(
                s.to_string().as_str(),
                "AXTextField" | "AXTextArea" | "AXComboBox"
            )
        })
    {
        return Ok(true);
    }
    // Some web editors are exposed as editable groups instead of text areas.
    Ok(flag("AXEditable") == Some(true) && attribute(field, "AXSelectedTextRange").is_some())
}

fn enable_electron_accessibility(pid: i32) -> bool {
    // Only ask an already-focused Electron process to expose its accessibility
    // tree. This cannot grant Speaky macOS accessibility permission.
    unsafe {
        let app: *mut Object =
            msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
        let url: *mut Object = msg_send![app, bundleURL];
        let path: CFStringRef = msg_send![url, path];
        if path.is_null() {
            return false;
        }
        let path = CFString::wrap_under_get_rule(path).to_string();
        if !std::path::Path::new(&path)
            .join("Contents/Frameworks/Electron Framework.framework")
            .is_dir()
        {
            return false;
        }
        let app = CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid));
        AXUIElementSetMessagingTimeout(app.as_CFTypeRef(), 0.2);
        AXUIElementSetAttributeValue(
            app.as_CFTypeRef(),
            CFString::new("AXManualAccessibility").as_concrete_TypeRef(),
            CFBoolean::true_value().as_CFTypeRef(),
        ) == 0
    }
}

fn bundle_id(pid: i32) -> Option<String> {
    unsafe {
        let app: *mut Object =
            msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
        let id: CFStringRef = msg_send![app, bundleIdentifier];
        (!id.is_null()).then(|| CFString::wrap_under_get_rule(id).to_string())
    }
}

// A terminal can expose an editable AXTextArea. Its normal paste command
// may execute a line even though Speaky never sent a Return keystroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteKind {
    Editor,
    Terminal,
    Rex,
}

impl PasteKind {
    fn for_bundle(bundle: &str) -> Self {
        match bundle {
            "com.superlogical.rex" => Self::Rex,
            "dev.herdr.app"
            | "com.apple.Terminal"
            | "com.googlecode.iterm2"
            | "com.mitchellh.ghostty"
            | "dev.warp.Warp-Stable" => Self::Terminal,
            _ => Self::Editor,
        }
    }

    fn prepare(self, text: &str) -> Option<Cow<'_, str>> {
        if self == Self::Editor {
            return Some(Cow::Borrowed(text));
        }
        // ASR can insert line breaks mid-dictation. Fold only the copy sent to
        // Rex. Never send Return, a bare CR, a tab, or terminal escape codes.
        let payload = if self == Self::Rex && text.contains('\n') {
            let single = text
                .lines()
                .map(|line| line.trim_matches(' '))
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            Cow::Owned(single)
        } else {
            Cow::Borrowed(text)
        };
        (!payload.trim().is_empty()
            && !payload
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')))
        .then_some(payload)
    }
}

fn frontmost_pid() -> Option<i32> {
    unsafe {
        let workspace: *mut Object = msg_send![class!(NSWorkspace), sharedWorkspace];
        let app: *mut Object = msg_send![workspace, frontmostApplication];
        let pid: i32 = msg_send![app, processIdentifier];
        (pid > 0).then_some(pid)
    }
}

fn focused_field(pid: i32) -> Option<CFType> {
    unsafe {
        let system = CFType::wrap_under_create_rule(AXUIElementCreateSystemWide());
        AXUIElementSetMessagingTimeout(system.as_CFTypeRef(), 0.2);
        // System-wide AX can return kAXErrorCannotComplete for a focused
        // terminal even though the application's own AX tree has its editor.
        // An explicit result owned by a different process is not a miss.
        let field = attribute(&system, "AXFocusedUIElement").or_else(|| {
            if frontmost_pid() != Some(pid) {
                return None;
            }
            let app = CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid));
            AXUIElementSetMessagingTimeout(app.as_CFTypeRef(), 0.2);
            attribute(&app, "AXFocusedUIElement")
        })?;
        if field.type_of() != AXUIElementGetTypeID() {
            return None;
        }
        let mut owner = 0;
        (AXUIElementGetPid(field.as_CFTypeRef(), &mut owner) == 0
            && owner == pid
            && frontmost_pid() == Some(pid))
        .then_some(field)
    }
}

fn focused_window(pid: i32) -> Option<CFType> {
    let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid)) };
    unsafe { AXUIElementSetMessagingTimeout(app.as_CFTypeRef(), 0.2) };
    attribute(&app, "AXFocusedWindow").or_else(|| {
        let field = focused_field(pid)?;
        let role = attribute(&field, "AXRole")?.downcast::<CFString>()?;
        (role.to_string() == "AXWindow").then_some(field)
    })
}

fn attribute(element: &CFType, name: &str) -> Option<CFType> {
    let name = CFString::new(name);
    let mut value = ptr::null();
    unsafe {
        let status = AXUIElementCopyAttributeValue(
            element.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            &mut value,
        );
        (status == 0 && !value.is_null()).then(|| CFType::wrap_under_create_rule(value))
    }
}

mod pasteboard;
use pasteboard::Pasteboard;

impl Target {
    pub(super) fn snapshot(&self) -> Result<String, String> {
        self.require_current()?;
        if self.window_scope {
            return Err("无法核对输入内容，请手动提交。".into());
        }
        attribute(&self.field, "AXValue")
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
            .ok_or("无法核对输入内容，请手动提交。".into())
    }
    pub(super) fn press(&self, shortcut: Option<char>) -> Result<(), String> {
        self.require_current()?;
        let (key, flags) = if let Some(c) = shortcut {
            let (key, _, shift) = speaky_core::hotkey::character_key(c, true)?;
            let mut flags = CGEventFlags::CGEventFlagCommand;
            if shift {
                flags |= CGEventFlags::CGEventFlagShift;
            }
            (key, flags)
        } else {
            (36, CGEventFlags::empty())
        };
        let src = CGEventSource::new(CGEventSourceStateID::Private).map_err(|_| PASTE_FAILED)?;
        let down = CGEvent::new_keyboard_event(src.clone(), key, true).map_err(|_| PASTE_FAILED)?;
        let up = CGEvent::new_keyboard_event(src, key, false).map_err(|_| PASTE_FAILED)?;
        down.set_flags(flags);
        up.set_flags(flags);
        self.require_current()?;
        down.post_to_pid(self.pid);
        up.post_to_pid(self.pid);
        Ok(())
    }
}

pub(super) fn locked() -> bool {
    unsafe {
        let raw = CGSessionCopyCurrentDictionary();
        if raw.is_null() {
            return true;
        }
        let dict = CFDictionary::<CFString, CFType>::wrap_under_create_rule(raw);
        let key = CFString::new("CGSSessionScreenIsLocked");
        let locked = dict
            .find(&key)
            .and_then(|v| v.downcast::<CFBoolean>())
            .is_some_and(|b| b == CFBoolean::true_value());
        locked
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Confirmed,
    Read,
    Changed,
    Blocked,
    Manual,
}

// A clipboard manager may be the first reader. Do not restore immediately
// on a receipt. Observable unchanged text is stronger evidence than a read.
fn settle(
    expected: Option<&(String, String)>,
    observed: Option<&str>,
    owned: bool,
    age: Duration,
    read_age: Option<Duration>,
) -> Option<Verdict> {
    if let (Some((_, after)), Some(seen)) = (expected, observed) {
        if seen == after {
            return Some(Verdict::Confirmed);
        }
    }
    if !owned {
        return Some(Verdict::Changed);
    }
    if let Some(elapsed) = read_age {
        let unchanged =
            matches!((expected,observed),(Some((before,_)), Some(seen)) if seen==before);
        if !unchanged {
            return (elapsed >= Duration::from_millis(750)).then_some(Verdict::Read);
        }
    }
    (age >= Duration::from_secs(2)).then_some(Verdict::Manual)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_terminal_text_area_gets_the_same_guard_as_a_terminal_window() {
        for bundle in [
            "dev.herdr.app",
            "com.superlogical.rex",
            "com.apple.Terminal",
            "com.mitchellh.ghostty",
            "com.googlecode.iterm2",
            "dev.warp.Warp-Stable",
        ] {
            let kind = PasteKind::for_bundle(bundle);
            assert_ne!(kind, PasteKind::Editor);
            assert!(kind.prepare("保留这一句 📝").is_some());
            for input in [
                "命令\r",
                "命令\t",
                "换行\n\t",
                "转义\x1b",
                "\0",
                "a\u{2028}b",
                "a\u{2029}b",
            ] {
                assert!(kind.prepare(input).is_none());
            }
        }
    }

    #[test]
    fn only_rex_folds_asr_line_breaks_and_never_sends_return() {
        let rex = PasteKind::for_bundle("com.superlogical.rex");
        let other = PasteKind::for_bundle("com.apple.Terminal");
        let editor = PasteKind::for_bundle("com.apple.TextEdit");
        for source in [
            "第一句\n第二句",
            "第一句 \r\n  第二句\n",
            "\n第一句\n\n第二句",
        ] {
            assert_eq!(rex.prepare(source).as_deref(), Some("第一句 第二句"));
            assert!(other.prepare(source).is_none());
            assert_eq!(editor.prepare(source).as_deref(), Some(source));
        }
        assert_eq!(rex.prepare("git\nstatus").as_deref(), Some("git status"));
        for input in ["\n\r\n", "a\r\rb\n", "a\x1b[201~\nb", "a\u{85}b"] {
            assert!(rex.prepare(input).is_none());
        }
    }

    #[test]
    fn verification_handles_slow_editors_without_false_notices() {
        let early = Duration::from_millis(50);
        let late = Duration::from_secs(2);
        let expected = ("old".into(), "oldnew".into());
        assert_eq!(settle(None, None, true, early, None), None);
        assert_eq!(settle(None, None, true, early, Some(early)), None);
        assert_eq!(
            settle(None, None, true, late, Some(late)),
            Some(Verdict::Read)
        );
        assert_eq!(settle(None, None, true, late, None), Some(Verdict::Manual));
        assert_eq!(
            settle(Some(&expected), Some("old"), true, late, Some(late)),
            Some(Verdict::Manual)
        );
        assert_eq!(
            settle(Some(&expected), Some("oldnew"), true, early, None),
            Some(Verdict::Confirmed)
        );
        assert_eq!(
            settle(Some(&expected), Some("oldNEW"), true, late, Some(late)),
            Some(Verdict::Read)
        );
        assert_eq!(
            settle(None, None, false, early, Some(early)),
            Some(Verdict::Changed)
        );
    }
}

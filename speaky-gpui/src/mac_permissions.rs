//! macOS permission state belongs to this running application. Never infer
//! accessibility access from a paste result, or microphone access from levels.
use super::{
    button, mac_dictation, onboarding::MicAccess, Icon, Speaky, ACCENT, BORDER, INK, MUTED,
};
use gpui::{div, prelude::*, px, rgb, Context, Div, FontWeight};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const WARNING: u32 = 0x8b4811;
const FEEDBACK: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Permissions {
    pub(super) accessibility: bool,
    pub(super) mic: MicAccess,
    checked_at: Option<Instant>,
}

impl Permissions {
    pub(super) fn read() -> Self {
        Self {
            accessibility: mac_dictation::has_access(),
            mic: MicAccess::current(),
            checked_at: None,
        }
    }

    fn update(&mut self, mut next: Self, manual: bool, now: Instant) -> bool {
        if manual {
            next.checked_at = Some(now);
        } else if self.accessibility == next.accessibility && self.mic == next.mic {
            next.checked_at = self
                .checked_at
                .filter(|time| now.duration_since(*time) < FEEDBACK);
        }
        if *self == next {
            return false;
        }
        *self = next;
        true
    }

    pub(super) fn access_label(&self) -> &'static str {
        if self.accessibility {
            "辅助功能已授权"
        } else {
            "辅助功能未授权"
        }
    }

    fn check_label(&self) -> &'static str {
        match (self.checked_at, self.accessibility) {
            (None, _) => "重新检测",
            (Some(_), true) => "已授权",
            (Some(_), false) => "仍未授权",
        }
    }

    fn ready(&self) -> bool {
        self.accessibility && self.mic == MicAccess::Authorized
    }

    pub(super) fn external_help(&self) -> &'static str {
        if self.accessibility {
            "辅助功能已授权，可自动粘贴。"
        } else {
            "听写结果会复制到剪贴板，请手动粘贴。"
        }
    }
}

fn application_path(executable: &Path) -> &Path {
    executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .unwrap_or(executable)
}

fn bundle_name(executable: &Path) -> Option<&str> {
    let bundle = application_path(executable);
    if bundle == executable {
        return None;
    }
    bundle.file_stem()?.to_str()
}

// A local trial can have a different Finder name while keeping the same
// signed identifier and data directory across updates.
pub(super) fn display_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(bundle_name)
            .unwrap_or("Speaky")
            .to_owned()
    })
}

impl Speaky {
    pub(super) fn refresh_permissions(&mut self, manual: bool, cx: &mut Context<Self>) {
        let next = Permissions::read();
        if next.mic != self.permissions.mic {
            self.reset_mic_diagnostics();
            self.tour.reset_mic_result();
        }
        if self.permissions.update(next, manual, Instant::now()) {
            cx.notify();
        }
    }

    pub(super) fn accessibility_panel(&self, settings: bool, cx: &mut Context<Self>) -> Div {
        let granted = self.permissions.accessibility;
        if !settings && self.permissions.ready() {
            return div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .rounded(px(12.))
                .bg(rgb(0xe8f3eb))
                .text_color(rgb(ACCENT))
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .px_4()
                .py_2()
                .children(
                    [
                        self.permissions.access_label(),
                        self.permissions.mic.label(),
                    ]
                    .map(|label| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(Icon::Check.render(ACCENT))
                            .child(label)
                    }),
                );
        }
        let path = std::env::current_exe()
            .ok()
            .map(|e| application_path(&e).to_owned());
        let name = path
            .as_deref()
            .and_then(Path::file_stem)
            .and_then(|name| name.to_str())
            .unwrap_or("Speaky");
        let message = if granted {
            format!("听写结束后，{name} 可以将文字粘贴到其他应用。")
        } else {
            // The destination has different titles across macOS releases.
            format!("请在系统权限列表中开启「{name}」，以便自动粘贴。")
        };
        let color = if granted { ACCENT } else { WARNING };
        let title = div()
            .flex()
            .items_center()
            .gap_1p5()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(color))
            .child(if granted { Icon::Check } else { Icon::Alert }.render(color))
            .child(self.permissions.access_label());
        let row =
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div().flex_1().min_w(px(0.)).child(title).child(
                        div()
                            .mt_1()
                            .text_color(rgb(INK))
                            .text_size(px(12.))
                            .child(message),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(settings, |actions| {
                            actions.child(
                                button(self.permissions.check_label(), false)
                                    .id("check-mac-permissions")
                                    .bg(rgb(if granted { 0xe0ede4 } else { 0xffefd7 }))
                                    .text_color(rgb(color))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_permissions(true, cx)
                                    })),
                            )
                        })
                        .when(!granted, |actions| {
                            actions.child(
                                button("打开系统设置", true)
                                    .id("open-mac-accessibility-settings")
                                    .on_click(|_, _, cx| {
                                        mac_dictation::open_accessibility_settings(cx)
                                    }),
                            )
                        }),
                );
        let complete = granted && (settings || self.permissions.ready());
        div()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(if complete { BORDER } else { 0xf0d4a7 }))
            .bg(rgb(if complete { 0xf1f8f3 } else { 0xfff8ec }))
            .px_4()
            .py_3()
            .child(row)
            .when(!settings, |panel| {
                let mic = self.permissions.mic;
                let allowed = mic == MicAccess::Authorized;
                let color = if allowed { ACCENT } else { WARNING };
                panel.child(
                    div()
                        .mt_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(rgb(0xf0d4a7))
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_color(rgb(color))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(
                                    if allowed { Icon::Check } else { Icon::Alert }.render(color),
                                )
                                .child(mic.label()),
                        )
                        .when(mic == MicAccess::NotDetermined, |row| {
                            row.child(button("允许麦克风", true).id("allow-mic-home").on_click(
                                cx.listener(|_, _, _, cx| {
                                    cx.spawn(async move |entity, cx| {
                                        crate::onboarding::microphone_permission().await;
                                        let _ = entity.update(cx, |view, cx| {
                                            view.refresh_permissions(false, cx)
                                        });
                                    })
                                    .detach();
                                }),
                            ))
                        })
                        .when(
                            matches!(mic, MicAccess::Unknown | MicAccess::Denied),
                            |row| {
                                row.child(
                                    button("打开麦克风设置", true)
                                        .id("mic-settings-home")
                                        .on_click(|_, _, cx| {
                                            cx.open_url(crate::onboarding::MIC_SETTINGS)
                                        }),
                                )
                            },
                        ),
                )
            })
            .when(!granted && settings, |area| {
                area.when_some(path, |area, path| {
                    area.child(
                        div()
                            .mt_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(rgb(MUTED))
                            .text_size(px(12.))
                            .child(div().min_w(px(0.)).flex_1().child(
                                "找不到应用？点「在访达中显示」，把选中的应用拖入权限列表。",
                            ))
                            .child(
                                button("在访达中显示", false)
                                    .id("reveal-mac-application")
                                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
                            ),
                    )
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(granted: bool) -> Permissions {
        Permissions {
            accessibility: granted,
            mic: MicAccess::Authorized,
            checked_at: None,
        }
    }

    #[test]
    fn grant_and_revocation_update_the_same_state_without_waiting_for_a_restart() {
        let now = Instant::now();
        let mut p = state(false);
        assert_eq!(p.access_label(), "辅助功能未授权");
        assert!(p.external_help().contains("手动粘贴"));
        assert!(!p.update(state(false), false, now));
        assert!(p.update(state(true), false, now));
        assert_eq!(p.access_label(), "辅助功能已授权");
        assert!(p.external_help().contains("自动粘贴"));
        assert!(p.update(state(false), false, now));
        assert_eq!(p.access_label(), "辅助功能未授权");
        assert_eq!(p.mic, MicAccess::Authorized);
    }

    #[test]
    fn microphone_and_automatic_paste_permissions_are_independent() {
        let mut permissions = state(true);
        for mic in [
            MicAccess::NotDetermined,
            MicAccess::Restricted,
            MicAccess::Denied,
            MicAccess::Unknown,
            MicAccess::Authorized,
        ] {
            let next = Permissions { mic, ..state(true) };
            assert!(permissions.update(next, false, Instant::now()));
            assert_eq!(permissions.mic, mic);
            assert_eq!(permissions.access_label(), "辅助功能已授权");
        }
    }

    #[test]
    fn a_manual_check_gives_feedback_even_when_nothing_changed() {
        let now = Instant::now();
        let mut p = state(false);
        assert_eq!(p.check_label(), "重新检测");
        assert!(p.update(state(false), true, now));
        assert_eq!(p.check_label(), "仍未授权");
        assert!(p.checked_at.is_some());
        assert!(!p.update(state(false), false, now + Duration::from_secs(2)));
        assert!(p.update(state(false), false, now + FEEDBACK));
        assert!(p.checked_at.is_none());
        p.update(state(false), true, now + FEEDBACK);
        p.update(state(true), false, now + FEEDBACK);
        assert!(p.checked_at.is_none());
        assert_eq!(p.check_label(), "重新检测");
        p.update(state(true), true, now + FEEDBACK);
        assert_eq!(p.check_label(), "已授权");
    }

    #[test]
    fn ready_requires_both_permissions() {
        for mic in [
            MicAccess::NotDetermined,
            MicAccess::Denied,
            MicAccess::Restricted,
            MicAccess::Unknown,
            MicAccess::Authorized,
        ] {
            for accessibility in [true, false] {
                let p = Permissions {
                    mic,
                    ..state(accessibility)
                };
                assert_eq!(p.ready(), accessibility && mic == MicAccess::Authorized);
            }
        }
    }

    #[test]
    fn the_settings_hint_identifies_the_running_build() {
        let path = Path::new("/Applications/Speaky P1.app/Contents/MacOS/speaky-gpui");
        assert_eq!(
            application_path(path),
            Path::new("/Applications/Speaky P1.app")
        );
        assert_eq!(bundle_name(path), Some("Speaky P1"));
        assert_eq!(
            bundle_name(Path::new("/Applications/Speaky.app/Contents/MacOS/Speaky")),
            Some("Speaky")
        );
        let cli = Path::new("/work/target/debug/speaky-gpui");
        assert_eq!(application_path(cli), cli);
        assert_eq!(bundle_name(cli), None);
    }
}

use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions,
};
use std::time::Duration;

pub(crate) const MESSAGE: &str = "语音识别内容已保存到剪贴板，请手动粘贴";

#[derive(Clone, Copy)]
enum Notice {
    Text(&'static str),
    #[cfg(target_os = "macos")]
    Accessibility,
}

impl Notice {
    #[cfg(target_os = "macos")]
    fn for_copy(authorized: bool) -> Self {
        if authorized {
            Self::Text(MESSAGE)
        } else {
            Self::Accessibility
        }
    }

    fn interactive(self) -> bool {
        match self {
            Self::Text(_) => false,
            #[cfg(target_os = "macos")]
            Self::Accessibility => true,
        }
    }

    fn panel(&self) -> gpui::Div {
        let panel = div()
            .size_full()
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(16.))
            .bg(rgb(0x21293c))
            .text_color(rgb(0xf0f6f7))
            .text_size(px(14.));
        match self {
            Self::Text(message) => panel
                .child(crate::icons::Icon::Copy.render(0x83e4d0))
                .child(*message),
            #[cfg(target_os = "macos")]
            Self::Accessibility => panel
                .child(crate::icons::Icon::Alert.render(0xffce86))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("辅助功能未授权"),
                        )
                        .child(
                            div()
                                .mt_1()
                                .text_size(px(12.))
                                .text_color(rgb(0xd6dce5))
                                .child(MESSAGE),
                        ),
                )
                .child(
                    crate::button("打开设置", false)
                        .id("notice-mac-accessibility")
                        .bg(rgb(0x83e4d0))
                        .on_click(|_, window, cx| {
                            window.remove_window();
                            crate::mac_dictation::open_accessibility_settings(cx);
                        }),
                ),
        }
    }
}

impl gpui::Render for Notice {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.panel()
    }
}

pub(crate) fn copied(cx: &mut App) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let notice = Notice::for_copy(crate::mac_dictation::has_access());
    #[cfg(not(target_os = "macos"))]
    let notice = Notice::Text(MESSAGE);
    display(cx, notice)
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn only_a_missing_permission_makes_the_copy_notice_actionable() {
    let regular = Notice::for_copy(true);
    let denied = Notice::for_copy(false);
    assert!(matches!(regular, Notice::Text(MESSAGE)));
    assert!(!regular.interactive());
    assert!(denied.interactive());
    // Build both GPUI trees. Duplicate interaction styles panic in debug builds.
    let _ = (regular.panel(), denied.panel());
}

pub(crate) fn notify(cx: &mut App, message: &'static str) -> Result<(), String> {
    display(cx, Notice::Text(message))
}

fn display(cx: &mut App, notice: Notice) -> Result<(), String> {
    #[cfg(windows)]
    let display_id =
        crate::windows_floating::display_id(crate::windows_floating::active_monitor(), cx);
    #[cfg(not(windows))]
    let display_id = None;
    let panel_size = if notice.interactive() {
        size(px(446.), px(78.))
    } else {
        size(px(430.), px(70.))
    };
    let bounds = Bounds::centered(display_id, panel_size, cx);
    let mut shown = Ok(());
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id,
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title(&format!("{} · 剪贴板", crate::display_name()));
                #[cfg(windows)]
                {
                    let drag = std::rc::Rc::new(crate::windows_floating::WindowDrag::new(
                        "clipboard-position.json",
                    ));
                    shown = crate::overlay::show_panel(window, &bounds, &drag, None);
                }
                #[cfg(target_os = "macos")]
                {
                    shown = crate::overlay::show_panel(window, &bounds, notice.interactive());
                }
                cx.new(|_| notice)
            },
        )
        .map_err(|e| e.to_string())?;
    if let Err(error) = shown {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        return Err(error);
    }
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        executor.timer(Duration::from_millis(120)).await;
        if handle
            .update(cx, |_, window, _| window.resize(panel_size))
            .is_err()
        {
            return;
        }
        #[cfg(target_os = "macos")]
        if notice.interactive() {
            for _ in 0..8 {
                executor.timer(Duration::from_secs(1)).await;
                if crate::mac_dictation::has_access() || crate::mac_dictation::locked() {
                    break;
                }
                if handle.read_with(cx, |_, _| ()).is_err() {
                    return;
                }
            }
        } else {
            executor.timer(Duration::from_secs(8)).await;
        }
        #[cfg(not(target_os = "macos"))]
        executor.timer(Duration::from_secs(8)).await;
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
    Ok(())
}

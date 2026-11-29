use super::{
    button, drafts, Page, RecordingDestination, RecordingStart, Speaky, ACCENT, BORDER, ERROR, INK,
    MUTED, SURFACE,
};
use gpui::{
    canvas, div, point, prelude::*, px, rgb, Context, Div, ExternalPaths, FontWeight, PathBuilder,
    PathPromptOptions,
};
use speaky_core::audio::{import_wav, WAV_IMPORT_FORMAT};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct RedesignFiles {
    picking: bool,
    importing: bool,
    last: Option<(String, PathBuf)>,
    error: Option<String>,
}

impl Speaky {
    fn file_task_busy(&self) -> bool {
        self.transcribing
            || self.recording.is_some()
            || self.unsaved.is_some()
            || self.recognition_model_busy()
            || self.redesign_files.importing
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        if self.file_task_busy() || self.redesign_files.picking {
            return;
        }
        self.redesign_files.picking = true;
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择要转写的 WAV 文件".into()),
        });
        cx.spawn(async move |entity, cx| {
            let selection = result.await;
            let _ = entity.update(cx, |view, cx| {
                view.redesign_files.picking = false;
                match selection {
                    Ok(Ok(Some(paths))) => view.import_files(&paths, cx),
                    Ok(Ok(None)) => (),
                    Ok(Err(error)) => {
                        view.redesign_files.error = Some(format!("打开文件选择器失败：{error}"))
                    }
                    Err(_) => view.redesign_files.error = Some("文件选择器已中断，请重试。".into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn import_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.file_task_busy() || self.redesign_files.picking {
            self.redesign_files.error = Some("请等待当前录音或识别任务结束，再导入文件。".into());
            cx.notify();
            return;
        }
        let [path] = paths else {
            self.redesign_files.error = Some("请一次选择一个音频文件。".into());
            cx.notify();
            return;
        };
        let source = path.clone();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        self.redesign_files.error = None;
        self.redesign_files.importing = true;
        let task = cx.background_spawn(async move { import_wav(&source) });
        cx.spawn(async move |entity, cx| {
            let imported = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.redesign_files.importing = false;
                match imported {
                    Ok(path) => {
                        view.redesign_files.last = Some((name, path.clone()));
                        view.archive = drafts::list();
                        if view.file_task_busy() {
                            view.redesign_files.error =
                                Some("录音已导入。当前任务结束后可以开始转写。".into());
                        } else {
                            view.transcribe(path, RecordingDestination::Archive, cx);
                        }
                    }
                    Err(error) => view.redesign_files.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn v30_files(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.redesign_files;
        let busy = self.file_task_busy() || state.picking;
        let drop_zone = div()
            .id("v30-file-drop")
            .w_full()
            .min_h(px(410.))
            .p_6()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .rounded(px(16.))
            .border_1()
            .border_dashed()
            .border_color(rgb(BORDER()))
            .bg(rgb(SURFACE()))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.border_color(rgb(ACCENT())))
            .on_drop(cx.listener(|view, dropped: &ExternalPaths, _, cx| {
                view.import_files(dropped.paths(), cx)
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    |bounds, (), window, _| {
                        let mut icon = PathBuilder::stroke(px(2.));
                        let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
                        icon.move_to(at(9., 3.));
                        for (x, y) in [
                            (25., 3.),
                            (35., 13.),
                            (35., 39.),
                            (7., 39.),
                            (7., 5.),
                            (9., 3.),
                        ] {
                            icon.line_to(at(x, y));
                        }
                        icon.move_to(at(25., 3.));
                        icon.line_to(at(25., 13.));
                        icon.line_to(at(35., 13.));
                        icon.move_to(at(21., 19.));
                        icon.line_to(at(21., 31.));
                        icon.move_to(at(15., 25.));
                        icon.line_to(at(21., 31.));
                        icon.line_to(at(27., 25.));
                        if let Ok(path) = icon.build() {
                            window.paint_path(path, rgb(MUTED()));
                        }
                    },
                )
                .size(px(42.)),
            )
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("拖入音频文件"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED()))
                    .child(WAV_IMPORT_FORMAT),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_2()
                    .child(
                        button("选择文件…", true)
                            .id("v30-file-pick")
                            .when(busy, |b| b.opacity(0.5))
                            .when(!busy, |b| {
                                b.on_click(cx.listener(|view, _, _, cx| view.choose_file(cx)))
                            }),
                    )
                    .child(
                        button("录制音频", false)
                            .id("v30-file-record")
                            .when(busy, |b| b.opacity(0.5))
                            .when(!busy, |b| {
                                b.on_click(cx.listener(|view, _, _, cx| {
                                    view.open_page(Page::Home, cx);
                                    view.toggle_recording(RecordingStart::Button, cx);
                                }))
                            }),
                    ),
            );
        let mut page = div()
            .flex()
            .flex_col()
            .gap_3()
            .text_color(rgb(INK()))
            .child(
                div()
                    .text_size(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("转录文件"),
            )
            .child(drop_zone);
        if state.importing {
            page = page.child("正在校验音频并保存至录音历史…");
        }
        if let Some(error) = &state.error {
            page = page.child(div().text_color(rgb(ERROR())).child(error.clone()));
        }
        if let Some((name, path)) = &state.last {
            let entry = self.archive.iter().find(|entry| entry.path == *path);
            let text = entry.and_then(|entry| match &entry.state {
                drafts::State::Transcribed { text } => Some(text),
                _ => None,
            });
            let mut latest = super::card()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()));
            if let Some(text) = text {
                latest = latest
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED()))
                            .child("ASR 原文"),
                    )
                    .child(text.clone());
                if let Some(organized) = entry.and_then(|entry| entry.organized.as_ref()) {
                    latest = latest
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED()))
                                .child("整理稿"),
                        )
                        .child(organized.text.clone());
                }
            } else if self.transcribing {
                latest = latest.child("正在转写…");
            } else {
                let retry = path.clone();
                latest = latest.child("原始录音已保存在历史中。").child(
                    button("转写录音", false)
                        .id("v30-file-retry")
                        .when(busy, |b| b.opacity(0.5))
                        .when(!busy, |b| {
                            b.on_click(cx.listener(move |view, _, _, cx| {
                                view.redesign_files.error = None;
                                view.transcribe(retry.clone(), RecordingDestination::Archive, cx);
                            }))
                        }),
                );
            }
            page = page.child(
                latest.when_some(self.transcript_feedback_for(path), |card, message| {
                    card.child(crate::settings::detail(message.to_owned()))
                }),
            );
        }
        page
    }
}

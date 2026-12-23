use super::*;
use crate::{RecordingDestination, RecordingStart};
use speaky_core::speaker::{self, RecordingTask};

#[derive(Default)]
pub(super) struct Profile {
    device: Option<String>,
    calibrated: bool,
    note: Option<String>,
    remaining: usize,
}

impl Profile {
    fn select(&mut self, device: Option<String>) {
        if device != self.device {
            self.note = None;
        }
        self.calibrated = device.as_deref().is_some_and(speaker::is_calibrated);
        self.device = device;
    }
}

impl Speaky {
    pub(crate) fn select_profile_device(&mut self, default: Option<String>) {
        let Some(config) = &self.settings.config else {
            return;
        };
        let a = &config.core.asr;
        let selected = a.audio_device_name.clone().or_else(|| {
            let index = a.audio_device?;
            self.settings
                .devices
                .iter()
                .find(|v| v.0 == index)
                .map(|v| v.1.clone())
        });
        self.settings.profile.select(selected.or(default));
    }

    pub(crate) fn process_profile(
        &mut self,
        task: RecordingTask,
        device: Option<String>,
        audio: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        self.transcribing = true;
        self.settings.profile.note = Some("正在本机比对…".into());
        let work = cx.background_spawn(async move {
            let result = task.run(device.as_deref(), &audio);
            (device, result)
        });
        cx.spawn(async move |entity, cx| {
            let (device, result) = work.await;
            let _ = entity.update(cx, |view, cx| {
                view.transcribing = false;
                view.saved_recording = None;
                view.settings.profile.select(device);
                view.status = result.unwrap_or_else(|e| format!("{e} 原录音已保留。"));
                view.settings.profile.note = Some(view.status.clone());
                cx.notify();
            });
        })
        .detach();
    }

    fn select_reference(&mut self, task: RecordingTask, cx: &mut Context<Self>) {
        self.voice.pause();
        self.transcribing = true;
        let selected = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                if task == RecordingTask::Enroll {
                    "登记我的声纹"
                } else {
                    "比对原声纹"
                }
                .into(),
            ),
        });
        cx.spawn(async move |entity, cx| {
            let result = match selected.await {
                Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                    let path = paths.remove(0);
                    if crate::hands_free::locked() {
                        Some(Err("已锁屏，未处理录音。".to_owned()))
                    } else {
                        let _ = entity.update(cx, |v, cx| {
                            v.settings.profile.note = Some("正在本机处理录音…".into());
                            cx.notify();
                        });
                        Some(
                            cx.background_spawn(async move { task.run_file(&path) })
                                .await,
                        )
                    }
                }
                Ok(Ok(_)) => None,
                _ => Some(Err("无法打开录音选择窗口。".to_owned())),
            };
            let _ = entity.update(cx, |v, cx| {
                v.transcribing = false;
                if let Some(result) = result {
                    v.status = result.unwrap_or_else(|e| e);
                    v.settings.profile.note = Some(v.status.clone());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_profile_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.pause();
        self.transcribing = true;
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "删除本机声纹和全部麦克风校准？",
            Some("免手监听将关闭。录音历史和原始文件会保留。"),
            &[
                gpui::PromptButton::cancel("取消"),
                gpui::PromptButton::new("删除声纹"),
            ],
            cx,
        );
        cx.spawn(async move |entity, cx| {
            let confirmed = matches!(answer.await, Ok(1));
            let _ = entity.update(cx, |v, cx| {
                v.transcribing = false;
                if confirmed && !crate::hands_free::locked() {
                    v.voice.disable_for_profile_removal();
                    let result = speaker::forget();
                    v.settings.profile.calibrated = false;
                    v.status = result
                        .map(|_| "声纹和校准已删除，监听已关闭。".to_owned())
                        .unwrap_or_else(|e| e);
                    v.settings.profile.note = Some(v.status.clone());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn poll_profile(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = self.recording.as_ref() else {
            return;
        };
        let RecordingDestination::Profile(task, _, start) = recording.destination else {
            return;
        };
        let seconds = recording.recorder.sample_count() / 16000;
        if crate::hands_free::locked() || start.elapsed().as_secs() > task.seconds() as u64 + 3 {
            self.cancel_recording(cx);
            self.settings.profile.note =
                Some("锁屏或录音中断。未修改声纹，已收录的音频保留在历史中。".into());
            cx.notify();
        } else if seconds >= task.seconds() {
            self.stop_recording(cx);
        } else if self.settings.profile.remaining != task.seconds() - seconds {
            self.settings.profile.remaining = task.seconds() - seconds;
            cx.notify();
        }
    }

    pub(super) fn profile_section(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let profile = &self.settings.profile;
        let enrolled = speaker::enrolled();
        let active_task = self.recording.as_ref().and_then(|r| match r.destination {
            RecordingDestination::Profile(task, ..) => Some(task),
            _ => None,
        });
        let recording = active_task.is_some();
        let busy = busy || self.starting || self.unsaved.is_some() || self.diagnostics.checking;
        let title = if !enrolled {
            "未登记"
        } else if profile.calibrated {
            "已应用设备校准"
        } else {
            "使用原声纹"
        };
        let mut controls = div().flex().items_center().gap_2().flex_wrap();
        let message;
        if let Some(task) = active_task {
            let prompt = if task == RecordingTask::Test {
                "请说「卡巴斯基，现在测试麦克风，卡巴斯基」"
            } else {
                "请用平时的音量单独说话"
            };
            message = format!("{prompt}，还剩 {} 秒。", profile.remaining);
            controls = controls.child(
                button("取消", false)
                    .id("profile-cancel")
                    .on_click(cx.listener(|v, _, _, cx| v.cancel_recording(cx))),
            );
        } else if !speaker::available() {
            message = "需先安装本地 CAM++ 模型。".to_owned();
        } else {
            message = if enrolled {
                "测试时说「卡巴斯基，现在测试麦克风，卡巴斯基」。录音仅保存在本机历史。"
            } else {
                "用自然音量连续说话。原录音保留在本机历史，不会转写。"
            }
            .to_owned();
            let action =
                |label: &'static str, id: &'static str, task: RecordingTask, primary: bool| {
                    button(label, primary)
                        .id(id)
                        .when(busy, |b| b.opacity(0.5).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(cx.listener(move |v, _, _, cx| {
                                if v.recording.is_some()
                                    || v.starting
                                    || v.transcribing
                                    || v.diagnostics.checking
                                {
                                    return;
                                }
                                v.settings.profile.note = None;
                                v.settings.profile.remaining = task.seconds();
                                v.begin_recording(
                                    drafts::new_path(),
                                    RecordingStart::Profile(task),
                                    cx,
                                );
                            }))
                        })
                };
            if enrolled {
                controls = controls
                    .child(action(
                        "测试 8 秒",
                        "profile-test",
                        RecordingTask::Test,
                        false,
                    ))
                    .child(action(
                        "校准 32 秒",
                        "profile-calibrate",
                        RecordingTask::Calibrate,
                        true,
                    ));
                if let Some(device) = profile.device.clone().filter(|_| profile.calibrated) {
                    controls = controls.child(
                        button("撤销校准", false)
                            .id("profile-reset")
                            .when(busy, |b| b.opacity(0.5).cursor_default())
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |v, _, _, cx| {
                                    v.voice.pause();
                                    let result = speaker::reset_calibration(&device);
                                    v.settings.profile.select(Some(device.clone()));
                                    v.settings.profile.note = Some(
                                        result
                                            .map(|_| format!("已撤销「{device}」的校准。"))
                                            .unwrap_or_else(|e| e),
                                    );
                                    cx.notify();
                                }))
                            }),
                    );
                }
            } else {
                controls = controls.child(action(
                    "登记 32 秒",
                    "profile-enroll",
                    RecordingTask::Enroll,
                    true,
                ));
            }
        }
        let mut row =
            div()
                .flex()
                .flex_col()
                .pb_2()
                .child(setting_row(title, Some(&message), controls));
        if let Some(name) = &profile.device {
            row = row.child(detail(format!("当前输入 · {name}")).px_4());
        }
        if let Some(note) = &profile.note {
            row = row.child(detail(note.clone()).px_4());
        }
        if !recording && (speaker::available() || enrolled) {
            let task = if enrolled {
                RecordingTask::Test
            } else {
                RecordingTask::Enroll
            };
            let tools = div()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .when(speaker::available(), |group| {
                    group.child(
                        button(
                            if enrolled {
                                "比对录音"
                            } else {
                                "用录音登记"
                            },
                            false,
                        )
                        .id("profile-import")
                        .when(busy, |b| b.opacity(0.5).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(cx.listener(move |v, _, _, cx| {
                                v.select_reference(task, cx);
                            }))
                        }),
                    )
                })
                .when(enrolled, |group| {
                    group.child(
                        button("删除声纹", false)
                            .id("profile-forget")
                            .when(busy, |b| b.opacity(0.5).cursor_default())
                            .when(!busy, |b| {
                                b.on_click(cx.listener(|v, _, window, cx| {
                                    v.confirm_profile_removal(window, cx);
                                }))
                            }),
                    )
                });
            row = row.child(
                setting_row(
                    "已有录音",
                    Some("M4A、WAV、MP3、FLAC。仅在本机读取前 3 分钟，不转写、不另存。"),
                    tools,
                )
                .border_t_1()
                .border_color(rgb(BORDER)),
            );
        }
        section("本地声纹", [row])
    }
}

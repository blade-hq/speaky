#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod benchmark;
#[cfg(windows)]
mod benchmark_ui;
mod clipboard_notice;
mod correction_ui;
mod diagnostics;
#[cfg(windows)]
mod floating_control;
#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
mod hands_free;
mod header_wave;
#[cfg(windows)]
mod hotkey_capture;
mod icons;
#[cfg(target_os = "macos")]
mod mac_dictation;
#[cfg(target_os = "macos")]
mod mac_permissions;
mod model_picker;
mod onboarding;
mod overlay;
mod polish_ui;
#[cfg(any(target_os = "macos", windows))]
mod service_ui;
mod settings;
mod studio_ui;
#[cfg(any(target_os = "macos", windows))]
mod terms_ui;
#[cfg(windows)]
mod window_chrome;
#[cfg(windows)]
mod windows_dialog;
#[cfg(windows)]
mod windows_floating;

use gpui::{
    div, point, prelude::*, px, rgb, size, App, Application, Bounds, ClipboardItem, Context, Div,
    FontWeight, KeyBinding, Menu, MenuItem, MouseButton, ScrollHandle, Stateful, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions,
};
use icons::Icon;
#[cfg(target_os = "macos")]
use mac_permissions::display_name;
use onboarding::{Anchor, Step};
#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
use speaky_core::speaker::RecordingTask;
use speaky_core::{
    audio, config, drafts, engines, history, hotkey, model_packs, pipeline, playback, polish,
    polish_benchmark, polish_preferences,
    session::{is_silent_recording, LivePreview, SILENT_INPUT},
    terms,
};
#[cfg(windows)]
use speaky_core::{dictation_target, local_models};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const BACKGROUND: u32 = 0xf5f5f2;
const RAIL: u32 = 0xeceee9;
const SURFACE: u32 = 0xffffff;
const SIDEBAR: u32 = 0xe9eee9;
const INK: u32 = 0x202924;
const MUTED: u32 = 0x526159;
const BORDER: u32 = 0xd7dfd8;
const ACCENT: u32 = 0x285848;
const ACCENT_INK: u32 = 0xffffff;
const SELECTION: u32 = 0xdcebe1;
const ERROR: u32 = 0x973a30;

#[cfg(not(target_os = "macos"))]
fn display_name() -> &'static str {
    "Speaky"
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    History,
    Terms,
    Settings,
    #[cfg(windows)]
    Benchmark,
}

gpui::actions!(
    speaky,
    [OpenSettings, Quit, FocusNext, FocusPrevious, DismissGuide]
);

#[cfg(target_os = "macos")]
embed_plist::embed_info_plist!("../Info.plist");

struct Recording {
    recorder: speaky_core::session::DurableRecorder,
    draft: PathBuf,
    destination: RecordingDestination,
    preview_enabled: bool,
    preview_pending: Option<uuid::Uuid>,
    preview: LivePreview,
    generation: uuid::Uuid,
    escape_down: bool,
    #[cfg(windows)]
    delivery_issue: Option<String>,
}

impl Recording {
    fn caption(&self) -> Option<&str> {
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        if let RecordingDestination::Profile(task, _, _) = self.destination {
            return Some(match task {
                RecordingTask::Test => "声纹测试 · 8 秒后自动结束",
                RecordingTask::Enroll => "本地声纹登记 · 32 秒后自动结束",
                RecordingTask::Calibrate => "麦克风校准 · 32 秒后自动结束",
            });
        }
        if !self.preview_enabled {
            return None;
        }
        if !self.preview.text.is_empty() {
            return Some(&self.preview.text);
        }
        Some(self.preview.error.as_deref().unwrap_or("等待语音…"))
    }
}

enum RecordingDestination {
    Archive,
    #[cfg(windows)]
    External(Option<dictation_target::DictationTarget>),
    #[cfg(target_os = "macos")]
    MacExternal,
    #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
    Voice(Box<speaky_core::hands_free::Turn>),
    #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
    Profile(RecordingTask, Option<String>, Instant),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordingStart {
    Button,
    Desktop,
    Resume,
    #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
    Profile(RecordingTask),
}

struct PendingSave {
    draft: PathBuf,
    audio: Vec<u8>,
    destination: RecordingDestination,
    transcribe_after_save: bool,
}

struct Speaky {
    #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
    voice: hands_free::Voice,
    #[cfg(target_os = "macos")]
    separating: bool,
    recording: Option<Recording>,
    starting: bool,
    stop_after_start: Option<bool>,
    #[cfg(windows)]
    startup_target: Option<Result<dictation_target::DictationTarget, String>>,
    #[cfg(target_os = "macos")]
    mac_delivery: Option<Result<Option<mac_dictation::Target>, String>>,
    #[cfg(target_os = "macos")]
    mac_delivery_generation: uuid::Uuid,
    global_hotkey: Option<hotkey::GlobalHotkey>,
    hotkey_status: String,
    #[cfg(target_os = "macos")]
    permissions: mac_permissions::Permissions,
    status: String,
    result: Option<(history::Target, String)>,
    correction: correction_ui::CorrectionEditor,
    transcribing: bool,
    transcript_scroll: ScrollHandle,
    header_wave: gpui::Entity<header_wave::HeaderWave>,
    page: Page,
    tour: onboarding::Tour,
    model_picker: model_picker::ModelPicker,
    #[cfg(windows)]
    benchmark: benchmark_ui::BenchmarkPage,
    archive: Vec<drafts::Entry>,
    saved_recording: Option<PathBuf>,
    unsaved: Option<PendingSave>,
    // Keep the last visible words on screen while the complete recording is decoded.
    finalizing_preview: String,
    overlay: Option<WindowHandle<overlay::RecordingOverlay>>,
    #[cfg(windows)]
    floating: Option<WindowHandle<floating_control::FloatingControl>>,
    #[cfg(windows)]
    floating_retry: bool,
    playback: Option<playback::Playback>,
    invalid_terms: Option<String>,
    settings: settings::SettingsPage,
    organizer_enabled: bool,
    organizer_learning: bool,
    organizer: polish_ui::Organizer,
    diagnostics: diagnostics::Diagnostics,
}

impl Speaky {
    fn studio_controls_active(&self) -> bool {
        !self.tour.is_active()
    }

    fn new(
        hotkey: Option<hotkey::GlobalHotkey>,
        hotkey_status: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let config = config::Config::load();
        let model_picker = model_picker::ModelPicker::new(config.as_ref().ok());
        let organizer = config.unwrap_or_default().llm;
        let archive = drafts::list();
        Self {
            #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
            voice: Default::default(),
            #[cfg(target_os = "macos")]
            separating: false,
            recording: None,
            starting: false,
            stop_after_start: None,
            #[cfg(windows)]
            startup_target: None,
            #[cfg(target_os = "macos")]
            mac_delivery: None,
            #[cfg(target_os = "macos")]
            mac_delivery_generation: uuid::Uuid::new_v4(),
            global_hotkey: hotkey,
            hotkey_status,
            #[cfg(target_os = "macos")]
            permissions: mac_permissions::Permissions::read(),
            status: String::new(),
            result: history::latest(&archive),
            correction: correction_ui::CorrectionEditor::default(),
            transcribing: false,
            transcript_scroll: ScrollHandle::new(),
            header_wave: cx.new(|_| header_wave::HeaderWave::default()),
            page: Page::Home,
            tour: onboarding::Tour::load(cx),
            model_picker,
            #[cfg(windows)]
            benchmark: benchmark_ui::BenchmarkPage::default(),
            archive,
            saved_recording: None,
            unsaved: None,
            finalizing_preview: String::new(),
            overlay: None,
            #[cfg(windows)]
            floating: None,
            #[cfg(windows)]
            floating_retry: false,
            playback: None,
            invalid_terms: None,
            settings: settings::SettingsPage::default(),
            organizer_enabled: organizer.enabled,
            organizer_learning: organizer.learns_preferences(),
            organizer: polish_ui::Organizer::default(),
            diagnostics: diagnostics::Diagnostics::default(),
        }
    }

    fn toggle_recording(&mut self, source: RecordingStart, cx: &mut Context<Self>) {
        if self.recording.is_some() || self.starting {
            self.stop_recording(cx);
        } else {
            self.begin_recording(drafts::new_path(), source, cx);
        }
    }

    fn recognition_model_busy(&self) -> bool {
        if self.starting {
            return true;
        }
        if self.correction.busy {
            return true;
        }
        #[cfg(windows)]
        if self.benchmark.is_running() {
            return true;
        }
        self.local_model_switching()
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.finish_recording(false, cx);
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        {
            self.voice.pause();
        }
        self.finish_recording(true, cx);
    }

    fn finish_recording(&mut self, cancelled: bool, cx: &mut Context<Self>) {
        if self.starting {
            self.stop_after_start = Some(cancelled);
            #[cfg(windows)]
            {
                if !cancelled {
                    self.startup_target =
                        Some(dictation_target::DictationTarget::capture_at_stop(None));
                }
            }
            #[cfg(target_os = "macos")]
            {
                self.mac_delivery = Some(mac_dictation::Target::capture());
            }
            self.status = "麦克风准备后将停止并保存。".into();
            cx.notify();
            return;
        }
        let Some(mut recording) = self.recording.take() else {
            return;
        };
        #[cfg(windows)]
        if let RecordingDestination::External(previous) = &recording.destination {
            if cancelled {
                if let Some(target) = previous.clone() {
                    let task = cx.background_spawn(async move { target.cancel_preview() });
                    cx.spawn(async move |entity, cx| {
                        if let Err(error) = task.await {
                            let _ = entity.update(cx, |view, cx| {
                                view.status = format!("录音已保留。{error}");
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }
            } else {
                recording.destination = RecordingDestination::External(
                    self.startup_target
                        .take()
                        .unwrap_or_else(|| {
                            dictation_target::DictationTarget::capture_at_stop(previous.as_ref())
                        })
                        .ok(),
                );
            }
        }
        #[cfg(target_os = "macos")]
        if !cancelled
            && self.mac_delivery.is_none()
            && matches!(
                recording.destination,
                RecordingDestination::MacExternal | RecordingDestination::Voice(_)
            )
        {
            self.mac_delivery = Some(mac_dictation::Target::capture());
        }
        #[cfg(all(windows, feature = "windows-hands-free"))]
        let cancelled = cancelled
            || (matches!(recording.destination, RecordingDestination::Voice(_))
                && !self.voice.capture_stop());
        if cancelled {
            recording.destination = RecordingDestination::Archive;
            self.finalizing_preview.clear();
        }
        self.close_overlay(cx);
        let audio = recording.recorder.stop();
        if audio.is_empty() {
            self.status = "没有收到音频，请检查麦克风权限。".into();
            if self.tour.at(Step::Record) {
                self.tour.record_issue = true;
            }
            #[cfg(windows)]
            {
                self.floating_retry = true;
            }
        } else {
            let transcribe_after_save = !cancelled
                && (recording.preview_enabled
                    || !matches!(recording.destination, RecordingDestination::Archive));
            #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
            let transcribe_after_save = transcribe_after_save
                && !matches!(recording.destination, RecordingDestination::Profile(..));
            if recording.preview_enabled && !cancelled {
                self.finalizing_preview = recording.preview.text;
            }
            self.persist(
                PendingSave {
                    draft: recording.draft,
                    audio,
                    destination: recording.destination,
                    transcribe_after_save,
                },
                cx,
            );
            if cancelled && self.unsaved.is_none() {
                self.status = "已取消转写，原始录音已保存在历史中。".into();
            }
        }
        cx.notify();
    }

    fn persist(&mut self, pending: PendingSave, cx: &mut Context<Self>) {
        let silent = is_silent_recording(&pending.audio);
        match drafts::save(&pending.draft, &pending.audio) {
            Ok(()) => {
                self.archive = drafts::list();
                self.saved_recording = Some(pending.draft.clone());
                self.status = if silent {
                    format!("录音已保存。{SILENT_INPUT}")
                } else {
                    String::new()
                };
                #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
                if let RecordingDestination::Profile(task, device, _) = pending.destination {
                    if !silent {
                        self.process_profile(task, device, pending.audio, cx);
                    }
                    return;
                }
                if !silent && pending.transcribe_after_save {
                    if self.tour.at(Step::Record)
                        && self.page == Page::Home
                        && matches!(&pending.destination, RecordingDestination::Archive)
                    {
                        self.tour.copied = false;
                        self.show_tour_step(Step::Result, cx);
                    }
                    self.transcribe(pending.draft, pending.destination, cx);
                } else if silent && self.tour.at(Step::Record) {
                    self.tour.record_issue = true;
                }
            }
            Err(error) => {
                self.status = format!("保存失败：{error}。音频仍在内存，请重试保存。");
                self.unsaved = Some(pending);
            }
        }
    }

    fn begin_recording(&mut self, draft: PathBuf, source: RecordingStart, cx: &mut Context<Self>) {
        if self.recording.is_some()
            || self.transcribing
            || self.unsaved.is_some()
            || self.recognition_model_busy()
        {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.mac_delivery_generation = uuid::Uuid::new_v4();
        }
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        self.voice.pause();
        self.model_picker.close();
        // Capture the editor for live previews while the microphone opens.
        #[cfg(windows)]
        let destination = if source == RecordingStart::Desktop {
            match dictation_target::DictationTarget::capture_foreground() {
                dictation_target::Foreground::Speaky => RecordingDestination::External(None),
                dictation_target::Foreground::External(target) => {
                    RecordingDestination::External(target)
                }
            }
        } else {
            RecordingDestination::Archive
        };
        #[cfg(target_os = "macos")]
        let destination = if source == RecordingStart::Desktop {
            RecordingDestination::MacExternal
        } else {
            RecordingDestination::Archive
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let destination = RecordingDestination::Archive;
        self.starting = true;
        self.stop_after_start = None;
        #[cfg(windows)]
        {
            self.startup_target = None;
        }
        #[cfg(target_os = "macos")]
        {
            self.mac_delivery = None;
        }
        self.status = "正在打开麦克风…".into();
        cx.notify();
        let opening_draft = draft.clone();
        let task = cx.background_spawn(async move {
            let config = config::Config::load().map_err(|error| error.to_string())?;
            speaky_core::session::open_recording(
                &config,
                &opening_draft,
                source == RecordingStart::Resume,
            )
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, move |view, cx| {
                view.starting = false;
                match result {
                    Ok((recorder, preview)) => {
                        view.tour.record_issue = false;
                        if view.tour.at(Step::Record) {
                            view.tour.request_reveal();
                        }
                        view.close_overlay(cx);
                        view.stop_playback();
                        view.finalizing_preview.clear();
                        view.transcript_scroll.set_offset(point(px(0.), px(0.)));
                        #[cfg(any(
                            target_os = "macos",
                            all(windows, feature = "windows-hands-free")
                        ))]
                        let (destination, preview_enabled) = match source {
                            RecordingStart::Profile(task) => (
                                RecordingDestination::Profile(
                                    task,
                                    recorder.input_name(),
                                    Instant::now(),
                                ),
                                false,
                            ),
                            _ => (destination, true),
                        };
                        #[cfg(not(any(
                            target_os = "macos",
                            all(windows, feature = "windows-hands-free")
                        )))]
                        let preview_enabled = true;
                        view.recording = Some(Recording {
                            recorder,
                            draft,
                            destination,
                            preview_enabled,
                            preview_pending: None,
                            preview,
                            generation: uuid::Uuid::new_v4(),
                            escape_down: hotkey::escape_pressed(),
                            #[cfg(windows)]
                            delivery_issue: None,
                        });
                        view.status.clear();
                        #[cfg(windows)]
                        {
                            view.floating_retry = false;
                        }
                        if let Some(cancelled) = view.stop_after_start.take() {
                            view.finish_recording(cancelled, cx);
                        } else {
                            view.show_recording_overlay(cx);
                        }
                    }
                    Err(error) => {
                        view.status = error;
                        view.stop_after_start = None;
                        if view.tour.at(Step::Record) {
                            view.tour.record_issue = true;
                        }
                        #[cfg(windows)]
                        {
                            view.floating_retry = true;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_recording_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = &self.recording else {
            return;
        };
        #[cfg(windows)]
        let show_controls = self.floating.is_none();
        #[cfg(not(windows))]
        let show_controls = true;
        if self.overlay.is_some() || (!show_controls && !recording.preview_enabled) {
            return;
        }
        let finish = cx.weak_entity();
        let cancel = cx.weak_entity();
        match overlay::RecordingOverlay::open(
            cx,
            show_controls,
            recording.caption().is_some(),
            move |cx| {
                let _ = finish.update(cx, Speaky::stop_recording);
            },
            move |cx| {
                let _ = cancel.update(cx, Speaky::cancel_recording);
            },
        ) {
            Ok(overlay) => self.overlay = Some(overlay),
            Err(error) => self.status = format!("录音中，悬浮窗未能打开：{error}"),
        }
    }

    #[cfg(windows)]
    fn set_floating_button_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if enabled && self.floating.is_none() {
            let app = cx.weak_entity();
            let cancel = cx.weak_entity();
            let handle = floating_control::FloatingControl::open(
                cx,
                move |cx| {
                    let _ = app.update(cx, |view, cx| {
                        view.toggle_recording(RecordingStart::Desktop, cx)
                    });
                },
                move |cx| {
                    let _ = cancel.update(cx, Speaky::cancel_recording);
                },
            )?;
            self.floating = Some(handle);
            self.close_overlay(cx);
            self.show_recording_overlay(cx);
            self.sync_floating(cx);
        } else if !enabled {
            if let Some(handle) = self.floating.take() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            self.close_overlay(cx);
            self.show_recording_overlay(cx);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn sync_floating(&self, cx: &mut Context<Self>) {
        use floating_control::State;
        let Some(handle) = self.floating else { return };
        let (state, level) = if let Some(recording) = &self.recording {
            (
                State::Recording {
                    delivery_issue: recording.delivery_issue.is_some(),
                },
                recording.recorder.get_audio_level(),
            )
        } else {
            let state = if self.starting {
                State::Busy("正在打开麦克风…")
            } else if self.transcribing {
                State::Transcribing
            } else if self.unsaved.is_some() {
                State::Busy("待保存录音")
            } else if self.correction.busy {
                State::Busy("保存修改中")
            } else if self.benchmark.is_running() {
                State::Busy("模型评测中")
            } else if self.local_model_switching() {
                State::Busy("切换模型中")
            } else if self.floating_retry {
                State::Retry
            } else {
                State::Idle
            };
            (state, 0.)
        };
        let _ = handle.update(cx, |panel, window, cx| panel.sync(state, level, window, cx));
    }

    fn close_overlay(&mut self, cx: &mut App) {
        if let Some(handle) = self.overlay.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn save_before_exit(&mut self, cx: &mut Context<Self>) {
        if self.starting {
            self.stop_after_start = Some(true);
            self.status = "正在打开麦克风，停止并保存后即可退出。".into();
            cx.notify();
            return;
        }
        if let Some(recording) = &mut self.recording {
            #[cfg(windows)]
            if let RecordingDestination::External(Some(target)) = &recording.destination {
                target.stop_preview();
            }
            recording.destination = RecordingDestination::Archive;
            recording.preview_enabled = false;
        }
        if let Some(pending) = &mut self.unsaved {
            pending.destination = RecordingDestination::Archive;
            pending.transcribe_after_save = false;
        }
        self.stop_recording(cx);
    }

    fn stop_playback(&mut self) {
        self.playback = None;
        #[cfg(windows)]
        {
            self.benchmark.playing = false;
        }
    }

    fn checkpoint(&mut self, cx: &mut Context<Self>) {
        if let Some(recording) = &mut self.recording {
            if let Err(error) = drafts::save(&recording.draft, &recording.recorder.wav_snapshot()) {
                self.status = format!("保存录音草稿失败：{error}");
                cx.notify();
            }
        }
    }

    fn poll_preview(&mut self, cx: &mut Context<Self>) {
        if self.starting && hotkey::escape_pressed() {
            self.cancel_recording(cx);
            return;
        }
        if let Some(recording) = &mut self.recording {
            let down = hotkey::escape_pressed();
            let cancel = down && !recording.escape_down;
            recording.escape_down = down;
            if cancel {
                self.cancel_recording(cx);
                return;
            }
        }
        let Some(recording) = &mut self.recording else {
            return;
        };
        #[cfg(windows)]
        {
            let issue = match &recording.destination {
                RecordingDestination::Archive => None,
                #[cfg(feature = "windows-hands-free")]
                RecordingDestination::Voice(_) | RecordingDestination::Profile(..) => None,
                RecordingDestination::External(None) => {
                    Some("开始时未找到输入框。结束后会尝试写入当前输入框。".into())
                }
                RecordingDestination::External(Some(target)) => target.delivery_issue(),
            };
            if recording.delivery_issue != issue {
                recording.delivery_issue = issue;
                cx.notify();
            }
        }
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        if matches!(&recording.destination,RecordingDestination::Voice(turn) if turn.live()) {
            return;
        }
        if !recording.preview_enabled
            || recording.preview_pending.is_some()
            || recording
                .preview
                .retry_after
                .is_some_and(|t| Instant::now() < t)
        {
            return;
        }
        let Some(chunk) = recording.recorder.wav_preview_since(
            recording.preview.phrase_start,
            recording.preview.last_decoded,
            recording.preview.text.is_empty(),
        ) else {
            return;
        };
        if chunk.wav.is_empty() {
            recording.preview.phrase_start =
                chunk.next_start_after_quiet(recording.preview.phrase_start);
            recording.preview.last_decoded = chunk.end;
            if self.status != SILENT_INPUT
                && recording.preview.text.is_empty()
                && recording.recorder.get_audio_level() == 0.0
            {
                self.status = SILENT_INPUT.into();
                cx.notify();
            }
            return;
        }
        if self.status == SILENT_INPUT {
            self.status.clear();
            cx.notify();
        }
        let draft = recording.draft.clone();
        let generation = recording.generation;
        recording.preview_pending = Some(generation);
        self.preview(draft, generation, chunk, cx);
    }

    fn activity(&self) -> Div {
        let mut counts = [0_usize; 7];
        for entry in &self.archive {
            if let Some(days) = entry
                .modified
                .and_then(|time| time.elapsed().ok())
                .map(|elapsed| elapsed.as_secs() / 86400)
                .filter(|days| *days < 7)
            {
                counts[6 - days as usize] += 1;
            }
        }
        let highest = (*counts.iter().max().unwrap_or(&0)).max(1) as f32;
        card()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("近七天"))
            .child(
                div()
                    .mt_3()
                    .flex()
                    .gap_1()
                    .children(counts.into_iter().enumerate().map(|(index, count)| {
                        let label = if index == 6 {
                            "24 小时".into()
                        } else {
                            format!("{} 天前", 6 - index)
                        };
                        let tooltip = format!("{label} · {count} 条录音");
                        div()
                            .id(("activity-day", index))
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(
                                div().h(px(37.)).flex().items_end().child(
                                    div()
                                        .w(px(12.))
                                        .h(px(3. + 32. * count as f32 / highest))
                                        .rounded_full()
                                        .bg(rgb(if count == 0 { BORDER } else { ACCENT })),
                                ),
                            )
                            .tooltip(move |_, cx| {
                                cx.new(|_| ActionTooltip(tooltip.clone().into())).into()
                            })
                    })),
            )
            .child(
                div()
                    .mt_2()
                    .flex()
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("6 天前")
                    .child("近 24 小时"),
            )
    }

    fn preview(
        &mut self,
        draft: PathBuf,
        generation: uuid::Uuid,
        chunk: audio::PreviewAudio,
        cx: &mut Context<Self>,
    ) {
        let audio::PreviewAudio { end, complete, wav } = chunk;
        self.model_picker.pending_previews += 1;
        let task = cx.background_spawn(async move {
            let config = config::Config::load().map_err(|error| error.to_string())?;
            let engine = engines::recognition_engine(&config)?;
            terms::transcribe(
                engine.as_ref(),
                &wav,
                &config.core.asr.language,
                engines::TranscriptionPass::Preview,
            )
            .map_err(|error| error.to_string())
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.model_picker.pending_previews -= 1;
                if view.model_picker.pending_previews == 0 && view.recording.is_none() {
                    cx.notify();
                }
                let Some(recording) = view.recording.as_mut().filter(|recording| {
                    recording.draft == draft && recording.preview_pending == Some(generation)
                }) else {
                    return;
                };
                recording.preview_pending = None;
                if !recording.preview_enabled || recording.generation != generation {
                    return;
                }
                match recording.preview.accept(end, complete, result) {
                    Ok(()) => {
                        recording.preview.error = None;
                        recording.preview.retry_after = None;
                        #[cfg(windows)]
                        if let RecordingDestination::External(Some(target)) = &recording.destination
                        {
                            target.preview(&recording.preview.text);
                        }
                        view.transcript_scroll.scroll_to_bottom();
                        cx.notify();
                    }
                    Err(error) => {
                        log::debug!("Recording preview failed: {error}");
                        recording.preview.error = Some(format!("实时转写暂时不可用：{error}"));
                        recording.preview.retry_after =
                            Some(Instant::now() + Duration::from_secs(4));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn transcribe(
        &mut self,
        draft: PathBuf,
        destination: RecordingDestination,
        cx: &mut Context<Self>,
    ) {
        if self.recording.is_some()
            || self.transcribing
            || self.unsaved.is_some()
            || self.recognition_model_busy()
        {
            return;
        }
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        if matches!(destination, RecordingDestination::Profile(..)) {
            return;
        }
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        if let RecordingDestination::Voice(turn) = destination {
            self.complete_voice(*turn, draft, cx);
            return;
        }
        #[cfg(target_os = "macos")]
        let mac_delivery_generation = {
            self.mac_delivery_generation = uuid::Uuid::new_v4();
            self.mac_delivery_generation
        };
        self.model_picker.close();
        self.transcribing = true;
        self.stop_playback();
        if self.saved_recording.as_ref() != Some(&draft) {
            self.finalizing_preview.clear();
        }
        let completed_draft = draft.clone();
        self.status.clear();
        #[cfg(target_os = "macos")]
        let mac_external = matches!(destination, RecordingDestination::MacExternal);
        let task = cx.background_spawn(async move {
            let config = config::Config::load().map_err(|error| error.to_string())?;
            let transcript = pipeline::transcribe_saved(&config, &draft)
                .map_err(|error| format!("{error}\n录音已保存至 {}", draft.display()))?;
            let text = transcript.text;
            #[cfg(windows)]
            let (mut status, mut fallback) = (transcript.notice, false);
            #[cfg(not(windows))]
            let (status, fallback) = (transcript.notice, false);
            #[cfg(windows)]
            if let RecordingDestination::External(target) = destination {
                match target
                    .ok_or_else(|| "停止时未找到可写的输入框。".to_owned())
                    .and_then(|target| target.deliver(&text))
                {
                    Ok(()) => status.push_str(" 已输入到停止时的输入框。"),
                    Err(error) => {
                        status.push_str(&format!(" {error}"));
                        fallback = true;
                    }
                }
            }
            Ok::<_, String>((text, status, fallback))
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.transcribing = false;
                view.archive = drafts::list();
                match result {
                    Ok((text, mut status, fallback)) => {
                        #[cfg(target_os = "macos")]
                        let mut fallback = fallback;
                        view.finalizing_preview.clear();
                        if view.saved_recording.as_ref() == Some(&completed_draft) {
                            view.saved_recording = None;
                        }
                        view.transcript_scroll.set_offset(point(px(0.), px(0.)));
                        #[cfg(target_os = "macos")]
                        if mac_external {
                            match view
                                .mac_delivery
                                .take()
                                .unwrap_or_else(|| Err("未找到停止时的输入框。".into()))
                            {
                                Ok(Some(target)) => {
                                    match target.insert(&text, mac_delivery_generation, cx) {
                                        Ok(notice) => status.push_str(notice),
                                        Err(error) => {
                                            fallback = error != mac_dictation::SECURE;
                                            status.push_str(&error);
                                        }
                                    }
                                }
                                Ok(None) => fallback = true,
                                Err(error) => {
                                    fallback = error != mac_dictation::SECURE;
                                    status.push_str(&error);
                                }
                            }
                        }
                        if fallback {
                            view.clipboard_fallback(&text, cx);
                            status.push_str(&view.status);
                        }
                        view.result = Some((history::Target::Draft(completed_draft), text));
                        view.status = status;
                    }
                    Err(error) => view.status = error,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn clipboard_fallback(&mut self, text: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if mac_dictation::protected_fallback() {
            self.status = "锁屏或密码框已阻止复制，转写保留在历史中。".into();
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        #[cfg(target_os = "macos")]
        self.refresh_permissions(false, cx);
        self.status = clipboard_notice::MESSAGE.into();
        if let Err(error) = clipboard_notice::copied(cx) {
            self.status.push_str(&format!("（{error}）"));
        }
    }

    #[cfg(target_os = "macos")]
    fn extract_speaker(&mut self, draft: PathBuf, cx: &mut Context<Self>) {
        if self.separating || self.recording.is_some() || self.transcribing {
            return;
        }
        self.separating = true;
        let task = cx.background_spawn(async move { speaky_core::separation::extract(&draft) });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.separating = false;
                view.archive = drafts::list();
                view.status = match result {
                    Ok(_) => "已生成声纹副本。请先试听，确认后再转写。".into(),
                    Err(error) => error,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn compare_recording(&mut self, draft: PathBuf, cx: &mut Context<Self>) {
        if self.recording.is_some()
            || self.transcribing
            || self.unsaved.is_some()
            || self.recognition_model_busy()
        {
            return;
        }
        self.model_picker.close();
        self.transcribing = true;
        self.stop_playback();
        self.status = "正在用所选模型测试这段录音…".into();
        let task = cx.background_spawn(async move {
            let audio = std::fs::read(&draft).map_err(|error| error.to_string())?;
            if is_silent_recording(&audio) {
                return Err(SILENT_INPUT.to_owned());
            }
            let config = config::Config::load().map_err(|error| error.to_string())?;
            let engine = engines::recognition_engine(&config)?;
            let model = engine.name().to_owned();
            let text = terms::transcribe(
                engine.as_ref(),
                &audio,
                &config.core.asr.language,
                engines::TranscriptionPass::Final,
            )
            .map_err(|error| error.to_string())?;
            if text.trim().is_empty() {
                return Err("未识别到文字。".to_owned());
            }
            drafts::save_comparison(&draft, &model, &text)
                .map_err(|error| format!("保存模型测试结果失败：{error}"))?;
            Ok::<_, String>(model)
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.transcribing = false;
                view.archive = drafts::list();
                view.status = match result {
                    Ok(model) => format!("{model} 的测试结果已显示在录音下方。"),
                    Err(error) => format!("模型测试失败：{error}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn button(label: impl Into<gpui::SharedString>, primary: bool) -> Div {
    action(primary).px_3().child(label.into())
}

fn action(primary: bool) -> Div {
    div()
        .h(px(30.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .bg(rgb(if primary { ACCENT } else { SIDEBAR }))
        .text_color(rgb(if primary { ACCENT_INK } else { INK }))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(if primary { 0x204b3e } else { BORDER })))
}

struct ActionTooltip(gpui::SharedString);

impl Render for ActionTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x27382f))
            .text_color(rgb(0xffffff))
            .text_size(px(11.))
            .child(self.0.clone())
    }
}

fn icon_button(icon: Icon, label: &'static str) -> Stateful<Div> {
    action(false)
        .id(label)
        .w(px(30.))
        .child(icon.render(INK))
        .tooltip(move |_, cx| cx.new(|_| ActionTooltip(label.into())).into())
}

fn card() -> Div {
    div()
        .p_4()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(SURFACE))
}

fn page_heading(title: &'static str, description: &'static str) -> Div {
    div()
        .min_w(px(0.))
        .flex_1()
        .child(
            div()
                .text_size(px(29.))
                .line_height(px(38.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(div().text_color(rgb(MUTED)).child(description))
}

fn home_command(title: impl Into<gpui::SharedString>, description: &str, color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .py_2()
        .min_h(px(58.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title.into()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(color))
                        .child(description.to_owned()),
                ),
        )
}

fn metric(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .py_2()
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(label))
        .child(
            div()
                .text_size(px(19.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(value),
        )
}

fn history_row() -> Div {
    div()
        .group("history-row")
        .flex()
        .items_start()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(BORDER))
        .hover(|row| row.bg(rgb(0xf3f7f3)))
}

fn history_meta(label: String) -> Div {
    div()
        .w(px(62.))
        .flex_none()
        .pt(px(4.))
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(rgb(MUTED))
        .child(label)
}

fn history_actions() -> Div {
    div().flex_none().flex().items_center().gap_1()
}

impl Speaky {
    fn nav_item(
        &self,
        page: Page,
        label: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.page == page;
        let color = if selected { ACCENT } else { MUTED };
        div()
            .id(("sidebar-page", page as usize))
            .relative()
            .h(px(40.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(7.))
            .when(
                self.studio_controls_active()
                    || (page == Page::History && self.tour.at(Step::Result)),
                |row| {
                    row.focusable()
                        .tab_stop(true)
                        .focus(|row| row.border_1().border_color(rgb(ACCENT)))
                },
            )
            .text_color(rgb(color))
            .when(selected, |row| {
                row.bg(rgb(SELECTION)).font_weight(FontWeight::SEMIBOLD)
            })
            .child(icon.render(color))
            .child(label)
            .when(page == Page::History, |row| {
                row.children(self.tour.mark(Anchor::HistoryLink))
            })
            .cursor_pointer()
            .hover(|row| row.bg(rgb(if selected { 0xd3e5d9 } else { SIDEBAR })))
            .on_click(cx.listener(move |view, _, _, cx| view.open_page(page, cx)))
    }

    fn settings_control(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = self.page == Page::Settings;
        icon_button(Icon::Settings, "设置")
            .size(px(36.))
            .w_full()
            .justify_start()
            .px_2()
            .gap_2()
            .child("设置")
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(if selected { SELECTION } else { SURFACE }))
            .when(self.studio_controls_active(), |button| {
                button
                    .focusable()
                    .tab_stop(true)
                    .focus(|style| style.border_color(rgb(ACCENT)))
            })
            .on_click(cx.listener(|view, _, _, cx| view.open_page(Page::Settings, cx)))
    }

    fn copy_recent_text(&mut self, cx: &mut Context<Self>) {
        if let Some((_, text)) = &self.result {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            if self.tour.at(Step::Result) {
                self.tour.copied = true;
                cx.notify();
            }
        }
    }

    fn home(&self, wide: bool, cx: &mut Context<Self>) -> Div {
        let result_text = self.result.as_ref().map_or("", |(_, text)| text.as_str());
        let completed = self
            .archive
            .iter()
            .filter(|entry| matches!(entry.state, drafts::State::Transcribed { .. }));
        let seconds = self
            .archive
            .iter()
            .map(|entry| entry.duration_seconds)
            .sum::<u64>();
        let characters: usize = completed
            .clone()
            .map(|entry| match &entry.state {
                drafts::State::Transcribed { text } => text.chars().count(),
                _ => 0,
            })
            .sum();
        let recording = self.recording.is_some();
        let preview = self.recording.as_ref().and_then(Recording::caption);
        let show_preview = self
            .recording
            .as_ref()
            .is_some_and(|recording| recording.preview_enabled);
        let saved_recording = self
            .saved_recording
            .as_ref()
            .filter(|_| !recording && !self.transcribing && self.unsaved.is_none());

        let can_record =
            !self.transcribing && self.unsaved.is_none() && !self.recognition_model_busy();
        let (record_label, record_icon) = if recording {
            ("停止并保存", Icon::Stop)
        } else {
            ("开始录音", Icon::Microphone)
        };
        let (record_state, state_color) = if recording {
            ("录音中", ERROR)
        } else if self.transcribing {
            ("正在转写", ACCENT)
        } else if self.unsaved.is_some() {
            ("等待保存", ERROR)
        } else if !can_record {
            ("模型处理中", ACCENT)
        } else {
            #[cfg(target_os = "macos")]
            {
                let access = self.permissions.mic;
                (
                    access.label(),
                    if access == onboarding::MicAccess::Authorized {
                        ACCENT
                    } else {
                        ERROR
                    },
                )
            }
            #[cfg(not(target_os = "macos"))]
            ("麦克风待命", ACCENT)
        };
        #[cfg(not(target_os = "macos"))]
        let (external_help, help_color) = ("点目标输入框，按快捷键开始，再按一次结束。", MUTED);
        #[cfg(target_os = "macos")]
        let (external_help, help_color) = (
            self.permissions.external_help(),
            if self.permissions.accessibility {
                ACCENT
            } else {
                MUTED
            },
        );
        let record_title = format!("在 {} 里录音", display_name());
        let controls = card()
            .p_4()
            .flex()
            .flex_col()
            .child(
                home_command(record_title, record_state, state_color)
                    .relative()
                    .children(self.tour.mark(Anchor::Record))
                    .child(
                        action(true)
                            .id("record-action")
                            .relative()
                            .h(px(39.))
                            .px_3()
                            .gap_2()
                            .text_size(px(13.))
                            .child(record_icon.render(ACCENT_INK))
                            .child(record_label)
                            .children(self.tour.mark(Anchor::RecordButton))
                            .when(
                                can_record
                                    && (self.studio_controls_active()
                                        || self.tour.at(Step::Record)),
                                |button| {
                                    button
                                        .focusable()
                                        .tab_stop(true)
                                        .focus(|style| style.border_2().border_color(rgb(INK)))
                                },
                            )
                            .when(!can_record, |button| button.opacity(0.5).cursor_default())
                            .when(can_record, |button| {
                                button.on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_recording(RecordingStart::Button, cx)
                                }))
                            }),
                    ),
            )
            .child(
                home_command("在其他应用中听写", external_help, help_color)
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(
                                self.hotkey_status.strip_prefix("全局快捷键 "),
                                |row, shortcut| row.child(studio_ui::keycap(shortcut)),
                            )
                            .child(button("更改", false).id("home-edit-shortcut").on_click(
                                cx.listener(|view, _, window, cx| {
                                    view.open_shortcut_settings(window, cx)
                                }),
                            )),
                    ),
            );
        #[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
        let controls = controls.child(self.voice_controls(cx));
        let controls = controls.child(
            div()
                .relative()
                .flex()
                .flex_col()
                .child(
                    home_command("识别模型", "使用本地模型或外部服务。", MUTED)
                        .border_t_1()
                        .border_color(rgb(BORDER))
                        .child(self.model_picker_button(cx)),
                )
                .children(self.model_picker_panel(cx))
                .children(self.tour.mark(Anchor::Model)),
        );

        let workspace = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_4()
            .child(controls)
            .child(self.input_status(cx));
        #[cfg(windows)]
        let workspace = workspace.when_some(
            self.recording
                .as_ref()
                .and_then(|recording| recording.delivery_issue.as_ref()),
            |column, issue| column.child(div().text_color(rgb(ERROR)).child(issue.clone())),
        );
        let workspace = workspace
            .child(
                card()
                    .relative()
                    .min_h(px(116.))
                    .children(self.tour.mark(Anchor::Transcript))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if recording && !show_preview {
                                "录音中"
                            } else if self.transcribing {
                                "转写中…"
                            } else if show_preview {
                                "实时转写"
                            } else if saved_recording.is_some()
                                && !self.finalizing_preview.is_empty()
                            {
                                "录音已保存 · 临时转写"
                            } else if saved_recording.is_some() {
                                "录音已保存"
                            } else {
                                "最近转写"
                            })
                            .when_some(
                                saved_recording.filter(|_| !self.recognition_model_busy()),
                                |row, draft| {
                                    let draft = draft.clone();
                                    row.child(
                                        button("转写", false).id("transcribe-saved").on_click(
                                            cx.listener(move |view, _, _, cx| {
                                                view.transcribe(
                                                    draft.clone(),
                                                    RecordingDestination::Archive,
                                                    cx,
                                                )
                                            }),
                                        ),
                                    )
                                },
                            )
                            .when(
                                !recording
                                    && !self.transcribing
                                    && self.saved_recording.is_none()
                                    && self.result.is_some(),
                                |row| {
                                    let mut buttons = div().flex().items_center().gap_2();
                                    if let Some((target, text)) = &self.result {
                                        buttons = buttons.children(self.correction_button(
                                            "edit-recent",
                                            target.clone(),
                                            text,
                                            cx,
                                        ));
                                    }
                                    row.child(buttons.child(
                                        icon_button(Icon::Copy, "复制文本").on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| view.copy_recent_text(cx)),
                                        ),
                                    ))
                                },
                            ),
                    )
                    .child(
                        div()
                            .id("transcript")
                            .mt_2()
                            .text_size(px(15.))
                            .line_height(px(25.))
                            .max_h(px(174.))
                            .overflow_y_scroll()
                            .track_scroll(&self.transcript_scroll)
                            .when(
                                if recording || self.transcribing {
                                    self.recording
                                        .as_ref()
                                        .is_some_and(|r| r.preview.text.is_empty())
                                } else {
                                    result_text.is_empty()
                                },
                                |text| text.text_color(rgb(MUTED)),
                            )
                            .child(if recording {
                                preview.unwrap_or_default().to_owned()
                            } else if self.transcribing || saved_recording.is_some() {
                                self.finalizing_preview.clone()
                            } else if result_text.is_empty() {
                                "转写结果会显示在这里。".into()
                            } else {
                                result_text.to_owned()
                            }),
                    ),
            )
            .child(self.home_links(cx));
        let summary = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(wide, |column| column.w(px(204.)).flex_none())
            .child(
                card()
                    .flex()
                    .flex_col()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("录音概览"))
                    .child(metric("转写字符", characters.to_string()))
                    .child(metric("录音条数", self.archive.len().to_string()))
                    .child(metric(
                        "录音总时长",
                        format!("{}:{:02}", seconds / 60, seconds % 60),
                    )),
            )
            .child(self.activity());
        let home = div().flex().flex_col().gap_4().child(
            div()
                .relative()
                .flex()
                .items_center()
                .gap_3()
                .px_1()
                .child(page_heading(
                    "听写工作台",
                    "录下语音、查看转写，也能把文字写入其他应用。",
                ))
                .children(self.tour.mark(Anchor::Workspace))
                .when(wide, |header| header.child(self.header_wave.clone())),
        );
        #[cfg(target_os = "macos")]
        let home = home.child(self.accessibility_panel(false, cx));
        home.child(
            div()
                .flex()
                .gap_4()
                .when(!wide, |layout| layout.flex_col())
                .child(workspace)
                .child(summary),
        )
    }

    fn home_links(&self, cx: &mut Context<Self>) -> Div {
        let links = [
            (
                Page::History,
                Icon::History,
                "录音历史",
                "回听录音，整理和复制文稿。",
            ),
            (
                Page::Terms,
                Icon::Terms,
                "个人词库",
                "补充人名、项目名和常用写法。",
            ),
            #[cfg(windows)]
            (
                Page::Benchmark,
                Icon::Benchmark,
                "模型评测",
                "用测试样本比较识别效果。",
            ),
            (
                Page::Settings,
                Icon::Settings,
                "听写设置",
                "调整麦克风、识别服务和语音整理。",
            ),
        ];
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("常用入口"));
        for (index, row) in links.chunks(2).enumerate() {
            section = section.child(div().flex().gap_3().children(row.iter().enumerate().map(
                |(offset, &(page, icon, title, detail))| {
                    card()
                        .id(("home-link", index * 2 + offset))
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .cursor_pointer()
                        .hover(|tile| tile.bg(rgb(SIDEBAR)).border_color(rgb(ACCENT)))
                        .when(self.studio_controls_active(), |tile| {
                            tile.focusable()
                                .tab_stop(true)
                                .focus(|tile| tile.border_color(rgb(ACCENT)))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(icon.render(ACCENT))
                                .child(title),
                        )
                        .child(settings::detail(detail))
                        .on_click(cx.listener(move |view, _, _, cx| view.open_page(page, cx)))
                },
            )));
        }
        section
    }

    fn history_page(&self, cx: &mut Context<Self>) -> Div {
        let older_text = history::standalone(&self.archive);
        #[cfg(target_os = "macos")]
        let can_extract = !self.separating
            && self.recording.is_none()
            && !self.transcribing
            && speaky_core::separation::available();
        #[cfg(target_os = "macos")]
        let notice = self
            .separating
            .then(|| settings::detail("正在本机分离人声，完成后将新增一条声纹副本…"));
        #[cfg(not(target_os = "macos"))]
        let notice: Option<Div> = None;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(page_heading(
                        "录音历史",
                        "回听原音、编辑转写，或用其他模型重新识别。",
                    ))
                    .child(self.model_picker_button(cx)),
            )
            .children(self.model_picker_panel(cx))
            .children(notice)
            .when(self.transcribing, |body| {
                body.child(div().text_color(rgb(MUTED)).child("正在转写…"))
            })
            .when(self.archive.is_empty() && older_text.is_empty(), |body| {
                body.child(
                    card()
                        .relative()
                        .children(self.tour.mark(Anchor::History))
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size(px(40.))
                                .flex_none()
                                .rounded(px(9.))
                                .bg(rgb(SIDEBAR))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::History.render(ACCENT)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("暂无录音"))
                                .child(settings::detail(
                                    "录音结束后，可在这里回听原声和查看转写。",
                                )),
                        )
                        .child(button("前往听写", false).id("history-empty-home").on_click(
                            cx.listener(|view, _, _, cx| view.open_page(Page::Home, cx)),
                        )),
                )
            })
            .when(!self.archive.is_empty() || !older_text.is_empty(), |body| {
                body.child(
                    div()
                        .overflow_hidden()
                        .rounded(px(11.))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .bg(rgb(SURFACE))
                        .children(self.archive.iter().enumerate().map(|(index, entry)| {
                            let play = entry.path.clone();
                            let extracted = entry.path.to_string_lossy().ends_with(".speaker.wav");
                            #[cfg(target_os = "macos")]
                            let extract_button = (can_extract && !extracted).then(|| {
                                let source = entry.path.clone();
                                button("提取我的声音", false)
                                    .id(("separate", index))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.extract_speaker(source.clone(), cx);
                                    }))
                            });
                            #[cfg(not(target_os = "macos"))]
                            let extract_button: Option<Div> = None;
                            let retry = entry.path.clone();
                            let resume = entry.path.clone();
                            let reveal = entry.path.clone();
                            let organize = entry.path.clone();
                            let (label, text, pending_action) = match &entry.state {
                                drafts::State::Draft => ("未转写", None, "转写"),
                                drafts::State::Cancelled => ("转写已取消", None, "重试"),
                                drafts::State::Transcribed { text } => ("", Some(text.clone()), ""),
                            };
                            let date = entry
                                .modified
                                .and_then(|time| time.elapsed().ok())
                                .map(|elapsed| match elapsed.as_secs() {
                                    0..=59 => "刚刚".to_owned(),
                                    60..=3599 => format!("{} 分钟前", elapsed.as_secs() / 60),
                                    3600..=86399 => format!("{} 小时前", elapsed.as_secs() / 3600),
                                    _ => format!("{} 天前", elapsed.as_secs() / 86400),
                                })
                                .unwrap_or_default();
                            history_row()
                                .id(("recording", index))
                                .when(index == 0, |row| {
                                    row.relative().children(self.tour.mark(Anchor::History))
                                })
                                .child(history_meta(format!(
                                    "{date}\n{}:{:02}",
                                    entry.duration_seconds / 60,
                                    entry.duration_seconds % 60
                                )))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .pt(px(4.))
                                        .when(text.is_none(), |body| body.text_color(rgb(MUTED)))
                                        .when(extracted, |body| {
                                            body.child(settings::detail(
                                                "声纹副本 · 可能漏字，请试听",
                                            ))
                                        })
                                        .child(text.clone().unwrap_or_else(|| label.into()))
                                        .children(extract_button)
                                        .when_some(entry.recognizer.clone(), |body, recognizer| {
                                            body.child(settings::detail(recognizer))
                                        })
                                        .when_some(text.as_deref(), |body, source| {
                                            body.child(self.organized_result(entry, source, cx))
                                        })
                                        .child(self.rewrite_debug(&entry.path, cx))
                                        .children(entry.comparisons.iter().map(|comparison| {
                                            div()
                                                .mt_1()
                                                .p_2()
                                                .rounded_md()
                                                .bg(rgb(SIDEBAR))
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(settings::detail(comparison.model.clone()))
                                                .child(comparison.text.clone())
                                        })),
                                )
                                .when_some(text.as_deref(), |row, source| {
                                    row.children(self.correction_button(
                                        ("edit-recording", index),
                                        history::Target::Draft(entry.path.clone()),
                                        source,
                                        cx,
                                    ))
                                })
                                .when(!self.recognition_model_busy(), |row| {
                                    let compare = entry.path.clone();
                                    row.child(
                                        button("测试模型", false)
                                            .id(("compare-recording", index))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |view, _, _, cx| {
                                                    view.compare_recording(compare.clone(), cx);
                                                }),
                                            ),
                                    )
                                })
                                .child(
                                    history_actions()
                                        .child(icon_button(Icon::Play, "播放录音").on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |view, _, _, cx| {
                                                if view.recording.is_none()
                                                    && view.unsaved.is_none()
                                                {
                                                    view.stop_playback();
                                                    match playback::Playback::start(&play) {
                                                        Ok(playback) => {
                                                            view.playback = Some(playback);
                                                            view.status.clear();
                                                        }
                                                        Err(error) => {
                                                            view.status =
                                                                format!("播放失败：{error}")
                                                        }
                                                    }
                                                    cx.notify();
                                                }
                                            }),
                                        ))
                                        .when(!self.recognition_model_busy(), |actions| {
                                            actions.child(
                                                if text.is_some() {
                                                    icon_button(Icon::Retry, "重新转写")
                                                } else {
                                                    button(pending_action, false)
                                                        .id(("transcribe-recording", index))
                                                }
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |view, _, _, cx| {
                                                        view.transcribe(
                                                            retry.clone(),
                                                            RecordingDestination::Archive,
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                            )
                                        })
                                        .when(
                                            !self.recognition_model_busy()
                                                && !matches!(
                                                    entry.state,
                                                    drafts::State::Transcribed { .. }
                                                ),
                                            |row| {
                                                row.child(button("继续录音", false).on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |view, _, _, cx| {
                                                        view.begin_recording(
                                                            resume.clone(),
                                                            RecordingStart::Resume,
                                                            cx,
                                                        );
                                                    }),
                                                ))
                                            },
                                        )
                                        .child(
                                            icon_button(Icon::Folder, "在访达中显示录音")
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.reveal_path(&reveal)
                                                    }),
                                                ),
                                        )
                                        .when_some(text, |row, text| {
                                            let original = text.clone();
                                            row.child(
                                                icon_button(Icon::Copy, "复制文本").on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(text.clone()),
                                                        );
                                                    }),
                                                ),
                                            )
                                            .when(
                                                self.organizer_enabled,
                                                |row| {
                                                    row.child(
                                                        button("整理", false)
                                                            .id(("organize-transcript", index))
                                                            .on_click(cx.listener(
                                                                move |view, _, _, cx| {
                                                                    view.organize_transcript(
                                                                        organize.clone(),
                                                                        original.clone(),
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                },
                                            )
                                        }),
                                )
                        }))
                        .children(older_text.into_iter().enumerate().map(
                            |(index, (target, text))| {
                                history_row()
                                    .id(("previous-transcript", index))
                                    .when(index == 0 && self.archive.is_empty(), |row| {
                                        row.relative().children(self.tour.mark(Anchor::History))
                                    })
                                    .child(history_meta("过往转写".into()))
                                    .child(
                                        div().flex_1().min_w(px(0.)).pt(px(4.)).child(text.clone()),
                                    )
                                    .children(self.correction_button(
                                        ("edit-previous", index),
                                        target,
                                        &text,
                                        cx,
                                    ))
                                    .child(
                                        history_actions()
                                            .invisible()
                                            .group_hover("history-row", |style| style.visible())
                                            .child(
                                                icon_button(Icon::Copy, "复制文本").on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(text.clone()),
                                                        );
                                                    }),
                                                ),
                                            ),
                                    )
                            },
                        )),
                )
            })
    }

    #[cfg(any(target_os = "macos", windows))]
    fn edit_terms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self
            .invalid_terms
            .clone()
            .map_or_else(terms::load, Ok)
            .map_err(|error| error.to_string())
            .and_then(|source| terms_ui::edit(window, &source));
        match editor {
            Ok(receiver) => cx
                .spawn(async move |view, cx| {
                    let (edited, result) = match receiver.await {
                        Ok(Ok(Some(edited))) => {
                            let result = terms::save(&edited).map_err(|error| error.to_string());
                            (Some(edited), result)
                        }
                        Ok(Ok(None)) => return,
                        Ok(Err(error)) => (None, Err(error)),
                        Err(_) => (None, Err("编辑窗口已关闭。".into())),
                    };
                    let _ = view.update(cx, |view, cx| {
                        view.status = match result {
                            Ok(()) => {
                                view.invalid_terms = None;
                                String::new()
                            }
                            Err(error) => {
                                if edited.is_some() {
                                    view.invalid_terms = edited;
                                }
                                format!("保存失败：{error}")
                            }
                        };
                        cx.notify();
                    });
                })
                .detach(),
            Err(error) => {
                self.status = format!("无法打开常用词编辑器：{error}");
                cx.notify();
            }
        }
    }

    fn terms_page(&self, wide: bool, cx: &mut Context<Self>) -> Div {
        let display = terms::load();
        let actions = div()
            .flex()
            .gap_2()
            .when(cfg!(any(target_os = "macos", windows)), |row| {
                row.child(button("编辑词表", true).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_view, _, _window, _cx| {
                        #[cfg(any(target_os = "macos", windows))]
                        _view.edit_terms(_window, _cx);
                    }),
                ))
            })
            .child(button("粘贴并保存", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if let Some(source) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        view.status = match terms::save(&source) {
                            Ok(()) => String::new(),
                            Err(error) => format!("保存失败：{error}"),
                        };
                        cx.notify();
                    }
                }),
            ))
            .child(icon_button(Icon::Copy, "复制词表").on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    if let Ok(source) = terms::load() {
                        cx.write_to_clipboard(ClipboardItem::new_string(source));
                    }
                }),
            ));
        let manual = card()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("手动添加"))
            .child(match display {
                Ok(text) if text.is_empty() => {
                    div().text_color(rgb(MUTED)).child("暂无手动添加的词。")
                }
                Ok(text) => div().child(text),
                Err(error) => div()
                    .text_color(rgb(ERROR))
                    .child(format!("无法读取手动词表：{error}")),
            });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_heading(
                "个人词库",
                "管理专有词，以及从改错词中学到的写法。",
            ))
            .child(actions)
            .child(
                div()
                    .flex()
                    .gap_3()
                    .when(!wide, |panel| panel.flex_col())
                    .child(div().flex_1().min_w(px(0.)).child(manual))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(self.learned_terms_card(cx)),
                    ),
            )
    }
}

impl Render for Speaky {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_tour(window, cx);
        let viewport = window.viewport_size();
        let wide = viewport.width >= px(860.);
        let tour_docked = self.tour.docked(viewport);
        let (status, status_color) = match (self.page, self.settings_notice()) {
            _ if self.unsaved.is_some() => (self.status.as_str(), ERROR),
            (Page::Settings, Some(Ok(message))) => (message.as_str(), ACCENT),
            (Page::Settings, Some(Err(message))) => (message.as_str(), ERROR),
            _ if self.status.is_empty()
                && self.global_hotkey.is_none()
                && self.page == Page::Home =>
            {
                (self.hotkey_status.as_str(), MUTED)
            }
            _ => (self.status.as_str(), MUTED),
        };
        let (status, status_color) = self
            .model_picker
            .switching_notice()
            .map(|notice| (notice, ACCENT))
            .or_else(|| {
                if status.is_empty() && self.model_picker.preloading {
                    self.model_picker
                        .preload_notice()
                        .map(|notice| (notice, MUTED))
                } else {
                    None
                }
            })
            .unwrap_or((status, status_color));
        let show_playback = self.playback.is_some();
        #[cfg(windows)]
        let show_playback = show_playback && !self.benchmark.playing;
        div()
            .size_full()
            .relative()
            .flex()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(INK))
            .text_size(px(13.))
            .line_height(px(19.))
            .child(
                div()
                    .w(px(164.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .pb_3()
                    .border_r_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(RAIL))
                    .child(
                        div()
                            .h(px(74.))
                            .flex()
                            .items_center()
                            .px_1()
                            .gap_2()
                            .text_size(px(if display_name() == "Speaky" { 19. } else { 17. }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(studio_ui::mark())
                            .child(div().min_w(px(0.)).truncate().child(display_name()))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move();
                            }),
                    )
                    .children(
                        [
                            (Page::Home, "工作台", Icon::Home),
                            (Page::History, "录音历史", Icon::History),
                            (Page::Terms, "词库", Icon::Terms),
                            #[cfg(windows)]
                            (Page::Benchmark, "模型评测", Icon::Benchmark),
                        ]
                        .map(|(page, label, icon)| self.nav_item(page, label, icon, cx)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .mt_1()
                            .pt_2()
                            .flex_col()
                            .border_t_1()
                            .border_color(rgb(BORDER))
                            .child(self.tour_entry(cx).px_1())
                            .child(self.settings_control(cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .when(cfg!(windows), |column| {
                        #[cfg(windows)]
                        let column = column.child(window_chrome::header(window.is_maximized()));
                        column
                    })
                    .when(!cfg!(windows), |column| {
                        column.child(
                            div()
                                .h(px(17.))
                                .flex_none()
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.start_window_move()
                                }),
                        )
                    })
                    .when(
                        !status.is_empty() || self.unsaved.is_some() || show_playback,
                        |page| {
                            page.child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .mx_5()
                                    .mb_2()
                                    .px_3()
                                    .py_2()
                                    .rounded(px(7.))
                                    .bg(rgb(SURFACE))
                                    .text_size(px(12.))
                                    .text_color(rgb(status_color))
                                    .children(self.tour.mark(Anchor::Status))
                                    .child(div().flex_1().min_w(px(0.)).child(status.to_owned()))
                                    .when(show_playback, |row| {
                                        row.child(button("停止播放", false).on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                view.stop_playback();
                                                cx.notify();
                                            }),
                                        ))
                                    })
                                    .when(self.unsaved.is_some(), |row| {
                                        row.child(button("重试保存", true).on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, _, cx| {
                                                if let Some(pending) = view.unsaved.take() {
                                                    view.persist(pending, cx);
                                                    cx.notify();
                                                }
                                            }),
                                        ))
                                    }),
                            )
                        },
                    )
                    .child(
                        div()
                            .id(self.page as usize)
                            .flex_1()
                            .min_h(px(0.))
                            .min_w(px(0.))
                            .overflow_y_scroll()
                            .when_some(self.tour.track_page(), |scroll, handle| {
                                scroll.track_scroll(handle)
                            })
                            .px_5()
                            .pt_2()
                            .pb_5()
                            .child(match self.page {
                                Page::Home => self.home(wide, cx),
                                Page::History => self.history_page(cx),
                                #[cfg(windows)]
                                Page::Benchmark => self.benchmark_page(cx),
                                Page::Terms => self.terms_page(wide, cx),
                                Page::Settings => self.settings_page(cx),
                            }),
                    )
                    .when(tour_docked, |column| {
                        column.children(self.tour_dock(viewport, cx))
                    }),
            )
            .when(self.tour.is_active(), |root| {
                root.key_context("SpeakyGuide")
                    .on_action(cx.listener(|view, _: &DismissGuide, window, cx| {
                        if view.recording.is_some() || view.starting {
                            view.cancel_recording(cx);
                        } else {
                            view.finish_tour(window, cx);
                        }
                    }))
                    .children(self.tour_overlay(tour_docked, cx))
            })
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--check-target")) {
        objc::rc::autoreleasepool(|| {
            let result = if mac_dictation::locked() {
                "屏幕已锁定。".to_owned()
            } else {
                match mac_dictation::Target::capture() {
                    Ok(Some(target)) => target
                        .require_current()
                        .map(|_| "已找到并复核前台输入目标。".to_owned())
                        .unwrap_or_else(|error| error),
                    Ok(None) => "请先聚焦其他应用的输入框。".to_owned(),
                    Err(error) => error,
                }
            };
            println!("{result}");
        });
        return;
    }
    // Launch via `open -n ... --args --check-permissions` to query this signed
    // app's identity, without registering hotkeys or loading audio devices.
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--check-permissions")) {
        objc::rc::autoreleasepool(|| {
            let permissions = mac_permissions::Permissions::read();
            println!(
                "{}\n{}",
                permissions.access_label(),
                permissions.mic.label()
            );
        });
        return;
    }
    Application::new().run(|cx: &mut App| {
        #[cfg(windows)]
        let display_id = std::env::var_os("SPEAKY_START_ON_SECONDARY")
            .filter(|value| value == "1")
            .and_then(|_| cx.primary_display())
            .and_then(|primary| {
                cx.displays()
                    .into_iter()
                    .find(|display| display.id() != primary.id())
                    .map(|display| display.id())
            });
        #[cfg(not(windows))]
        let display_id = None;
        let bounds = Bounds::centered(display_id, size(px(1030.), px(690.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(665.), px(435.))),
                    display_id,
                    window_background: if cfg!(windows) {
                        WindowBackgroundAppearance::Opaque
                    } else {
                        WindowBackgroundAppearance::Blurred
                    },
                    titlebar: Some(TitlebarOptions {
                        title: Some(display_name().into()),
                        appears_transparent: cfg!(any(windows, target_os = "macos")),
                        traffic_light_position: cfg!(target_os = "macos")
                            .then(|| point(px(18.), px(18.))),
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    #[cfg(windows)]
                    window_chrome::hide_frame_border(window);
                    window.on_window_should_close(cx, |window, cx| {
                        window.dispatch_action(Box::new(Quit), cx);
                        false
                    });
                    cx.new(|cx| {
                        let startup_config = config::Config::load();
                        #[cfg(windows)]
                        let release_gpu = startup_config.as_ref().ok().is_some_and(|c| {
                            c.engine.current == "remote" || config::Framework::selected(c).is_some()
                        }) && local_models::has_owned_manager();
                        let shortcut = startup_config
                            .as_ref()
                            .map(settings::selected_shortcut)
                            .unwrap_or_default();
                        let (hotkey, hotkey_status) = match hotkey::GlobalHotkey::register(shortcut)
                        {
                            Ok((handle, presses)) => {
                                settings::listen_for_hotkey(presses, cx);
                                (Some(handle), format!("全局快捷键 {}", shortcut.label()))
                            }
                            Err(error) => (None, error),
                        };
                        let executor = cx.background_executor().clone();
                        cx.spawn(async move |entity, cx| loop {
                            executor.timer(Duration::from_secs(2)).await;
                            if entity
                                .update(cx, |view, cx| {
                                    #[cfg(target_os = "macos")]
                                    view.refresh_permissions(false, cx);
                                    #[cfg(any(
                                        target_os = "macos",
                                        all(windows, feature = "windows-hands-free")
                                    ))]
                                    view.refresh_default_input(cx);
                                    view.checkpoint(cx);
                                })
                                .is_err()
                            {
                                break;
                            }
                        })
                        .detach();
                        let executor = cx.background_executor().clone();
                        cx.spawn(async move |entity, cx| loop {
                            executor.timer(Duration::from_millis(65)).await;
                            if entity
                                .update(cx, |view, cx| {
                                    view.poll_preview(cx);
                                    #[cfg(any(
                                        target_os = "macos",
                                        all(windows, feature = "windows-hands-free")
                                    ))]
                                    view.poll_profile(cx);
                                    #[cfg(any(
                                        target_os = "macos",
                                        all(windows, feature = "windows-hands-free")
                                    ))]
                                    view.poll_voice(cx);
                                    if view.diagnostics.checking {
                                        cx.notify();
                                    }
                                    if view.page == Page::Home {
                                        let level = view
                                            .recording
                                            .as_ref()
                                            .map(|recording| recording.recorder.get_audio_level());
                                        view.header_wave
                                            .update(cx, |wave, _| wave.set_level(level));
                                    }
                                    if let (Some(recording), Some(handle)) =
                                        (&view.recording, view.overlay)
                                    {
                                        let activity = recording.recorder.voice_activity();
                                        let _ = handle.update(cx, |panel, _, cx| {
                                            panel.push_activity(activity, recording.caption(), cx)
                                        });
                                    }
                                    #[cfg(windows)]
                                    if view.recording.is_some() && view.floating.is_some() {
                                        view.sync_floating(cx);
                                    }
                                    if let Some(playback) = &mut view.playback {
                                        match playback.is_finished() {
                                            Ok(false) => {}
                                            result => {
                                                if let Err(error) = result {
                                                    view.status = format!("播放失败：{error}");
                                                }
                                                view.stop_playback();
                                                cx.notify();
                                            }
                                        }
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        })
                        .detach();
                        let mut view = Speaky::new(hotkey, hotkey_status, cx);
                        #[cfg(target_os = "macos")]
                        cx.observe_window_activation(window, |view, window, cx| {
                            if window.is_window_active() {
                                view.refresh_permissions(false, cx);
                            }
                        })
                        .detach();
                        view.show_first_tour(window, cx);
                        #[cfg(any(target_os = "macos", windows))]
                        view.resolve_framework_name(cx);
                        #[cfg(windows)]
                        if release_gpu {
                            view.release_local_model(cx);
                        }
                        if let Ok(config) = startup_config {
                            view.preload_selected_model(config, cx);
                        }
                        view
                    })
                },
            )
            .expect("could not open Speaky");
        cx.on_app_quit(move |cx| {
            let _ = window.update(cx, |view, _, cx| {
                view.save_before_exit(cx);
                if let Some(pending) = view.unsaved.take() {
                    view.persist(pending, cx);
                }
                view.stop_playback();
                #[cfg(windows)]
                if let Some(handle) = view.floating.take() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
            async {
                if let Err(error) = model_packs::shutdown() {
                    log::warn!("释放本地模型失败：{error}");
                }
            }
        })
        .detach();
        cx.on_action(move |_: &OpenSettings, cx| {
            let _ = window.update(cx, |view, _, cx| view.open_page(Page::Settings, cx));
        });
        cx.on_action(move |_: &FocusNext, cx| {
            let _ = window.update(cx, |_, window, _| window.focus_next());
        });
        cx.on_action(move |_: &FocusPrevious, cx| {
            let _ = window.update(cx, |_, window, _| window.focus_prev());
        });
        cx.on_action(move |_: &Quit, cx| {
            let ready = window.update(cx, |view, _, cx| {
                view.save_before_exit(cx);
                if view.unsaved.is_some() {
                    return false;
                }
                if view.starting || view.transcribing || view.correction.busy {
                    view.status = "正在保存转写结果，完成后即可退出。".into();
                    cx.notify();
                    return false;
                }
                view.stop_playback();
                true
            });
            if ready.unwrap_or(true) {
                cx.quit();
            }
        });
        cx.bind_keys([
            KeyBinding::new(if cfg!(windows) { "ctrl-q" } else { "cmd-q" }, Quit, None),
            KeyBinding::new(
                if cfg!(windows) { "ctrl-," } else { "cmd-," },
                OpenSettings,
                None,
            ),
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrevious, None),
            KeyBinding::new("escape", DismissGuide, Some("SpeakyGuide")),
        ]);
        cx.set_menus(vec![Menu {
            name: display_name().into(),
            items: vec![
                MenuItem::action("设置…", OpenSettings),
                MenuItem::action(format!("退出 {}", display_name()), Quit),
            ],
        }]);
        cx.activate(true);
        #[cfg(windows)]
        let _ = window.update(cx, |view, _, cx| {
            cx.observe_self(|view, cx| view.sync_floating(cx)).detach();
            let enabled = config::Config::load()
                .unwrap_or_default()
                .desktop
                .windows_floating_button;
            if let Err(error) = view.set_floating_button_enabled(enabled, cx) {
                view.status = format!("桌面悬浮按钮未能打开：{error}");
                cx.notify();
            }
        });
    });
}

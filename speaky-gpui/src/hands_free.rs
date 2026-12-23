use super::*;
#[cfg(target_os = "macos")]
pub(super) use mac_dictation::locked;
#[cfg(target_os = "macos")]
use mac_dictation::Target;
#[cfg(windows)]
mod windows;
use speaky_core::hands_free::{Action, Listener, Signal, Turn};
#[cfg(windows)]
pub(super) use windows::locked;

// Only an already-running default input can enter recovery. A deliberate
// stop, a lock or a new session always cancels the scheduled attempts.
struct Reconnect {
    next: Instant,
    failures: usize,
    opened: Option<Instant>,
}

impl Reconnect {
    fn retry(&mut self, now: Instant) -> bool {
        let Some(&delay) = [1, 2, 4, 8].get(self.failures) else {
            return false;
        };
        self.opened = None;
        self.failures += 1;
        self.next = now + Duration::from_secs(delay);
        true
    }
}

#[derive(Default)]
pub(super) struct Voice {
    enabled: bool,
    speaker_bypass: bool,
    rescue: bool,
    listener: Option<Listener>,
    opening: bool,
    generation: u64,
    #[cfg(target_os = "macos")]
    pending: Option<(Target, String, Instant)>,
    #[cfg(windows)]
    target: Option<Result<dictation_target::DictationTarget, String>>,
    finishing: bool,
    last_check: Option<Instant>,
    checking_input: bool,
    reconnect: Option<Reconnect>,
    config_time: Option<std::time::SystemTime>,
}
impl Voice {
    pub(super) fn disable_for_profile_removal(&mut self) {
        self.pause();
        self.enabled = false;
        self.speaker_bypass = false;
        self.rescue = false;
    }

    fn reconnect_default(&mut self, now: Instant) {
        self.pause();
        self.reconnect = Some(Reconnect {
            next: now,
            failures: 0,
            opened: None,
        });
    }

    // Some drivers deliver a single buffer and then stop. A short-lived
    // open consumes the existing retry budget instead of starting a new one.
    fn stalled_default(&mut self, now: Instant) -> bool {
        let previous = self.reconnect.take();
        self.reconnect_default(now);
        if previous.is_some() {
            self.reconnect = previous;
            return self.failed_to_open(now);
        }
        true
    }

    fn waiting_for_mic(&self, now: Instant) -> bool {
        self.reconnect
            .as_ref()
            .is_some_and(|retry| now < retry.next)
    }

    fn failed_to_open(&mut self, now: Instant) -> bool {
        if self
            .reconnect
            .as_mut()
            .is_some_and(|retry| retry.retry(now))
        {
            return true;
        }
        self.reconnect = None;
        self.enabled = false;
        false
    }

    pub(super) fn pause(&mut self) {
        self.generation += 1;
        self.reconnect = None;
        self.listener = None;
        #[cfg(target_os = "macos")]
        {
            self.pending = None;
        }
        #[cfg(windows)]
        {
            self.target = None;
        }
    }
}

impl Speaky {
    // Rebind only an idle listener. Never splice a second microphone into
    // a recording, or use a requested device index for speaker calibration.
    pub(super) fn refresh_default_input(&mut self, cx: &mut Context<Self>) {
        if self.voice.checking_input
            || self.recording.is_some()
            || self.starting
            || self.transcribing
            || (self.page != Page::Settings
                && !self
                    .voice
                    .listener
                    .as_ref()
                    .is_some_and(Listener::follows_default))
        {
            return;
        }
        self.voice.checking_input = true;
        let generation = self.voice.generation;
        let task = cx.background_spawn(async { audio::AudioRecorder::default_input_name() });
        cx.spawn(async move |entity, cx| {
            let default = task.await;
            let _ = entity.update(cx, |view, cx| {
                view.voice.checking_input = false;
                if view.voice.generation != generation
                    || view.recording.is_some()
                    || view.starting
                    || view.transcribing
                {
                    return;
                }
                if view
                    .voice
                    .listener
                    .as_ref()
                    .is_some_and(|l| l.default_changed(default.as_deref()))
                {
                    view.voice.reconnect_default(Instant::now());
                    view.status = "默认麦克风已更换，正在重新连接。".into();
                    cx.notify();
                }
                if view.page == Page::Settings {
                    view.select_profile_device(default);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn voice_controls(&self, cx: &mut Context<Self>) -> Div {
        let on = self.voice.enabled;
        #[cfg(target_os = "macos")]
        let (confirm, can_separate) = (
            self.voice.pending.is_some(),
            speaky_core::separation::accelerated(),
        );
        #[cfg(windows)]
        let (confirm, can_separate) = (false, false);
        let state = if !on {
            "说「卡巴斯基」开始，再说一次结束"
        } else if confirm {
            "等待「确认提交」 · 20 秒内有效"
        } else if matches!(
            self.recording.as_ref().map(|r| &r.destination),
            Some(RecordingDestination::Profile(..))
        ) {
            "声纹录音中 · 已暂停监听"
        } else if self.recording.is_some() {
            "说「卡巴斯基」结束，或「取消卡巴斯基」"
        } else if let Some(listener) = &self.voice.listener {
            listener
                .rescue_status()
                .unwrap_or(if listener.calibrated() {
                    "已校准 · 卡巴斯基"
                } else {
                    "正在听唤醒词 · 卡巴斯基"
                })
        } else if self.voice.reconnect.is_some() {
            "正在重连默认麦克风…"
        } else if self.voice.opening {
            "正在准备麦克风…"
        } else {
            "暂时停止监听"
        };
        home_command("免手听写", state, if on { ACCENT } else { MUTED })
            .border_t_1()
            .border_color(rgb(BORDER))
            .when(!self.voice.speaker_bypass && can_separate, |row| {
                let busy = self.recording.is_some() || self.transcribing;
                row.child(
                    button(
                        if self.voice.rescue {
                            "抗干扰开"
                        } else {
                            "抗干扰关"
                        },
                        self.voice.rescue,
                    )
                    .id("rescue-wake")
                    .when(busy, |b| b.opacity(0.5).cursor_default())
                    .when(!busy, |b| {
                        b.on_click(cx.listener(|view, _, _, cx| {
                            view.voice.pause();
                            view.voice.rescue = !view.voice.rescue;
                            view.status = if view.voice.rescue {
                                "多人说话时按需调用 GPU 核对起停词，耗电会增加。听写仍使用原声。"
                            } else {
                                "已关闭抗干扰唤醒。"
                            }
                            .into();
                            cx.notify();
                        }))
                    }),
                )
            })
            .when(speaky_core::speaker::enrolled(), |row| {
                let busy = self.recording.is_some() || self.transcribing;
                row.child(
                    button(
                        if self.voice.speaker_bypass {
                            "声纹关"
                        } else {
                            "声纹开"
                        },
                        !self.voice.speaker_bypass,
                    )
                    .id("verify-speaker")
                    .when(busy, |b| b.opacity(0.5).cursor_default())
                    .when(!busy, |b| {
                        b.on_click(cx.listener(|view, _, _, cx| {
                            view.voice.pause();
                            view.voice.speaker_bypass = !view.voice.speaker_bypass;
                            view.voice.rescue = false;
                            view.status = if view.voice.speaker_bypass {
                                "本次运行允许任何人唤醒，重启将恢复声纹验证。"
                            } else {
                                "唤醒与结束时在本机验证声纹。"
                            }
                            .into();
                            cx.notify();
                        }))
                    }),
                )
            })
            .child(
                button(if on { "关闭监听" } else { "开启监听" }, on)
                    .id("toggle-voice")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.voice.enabled = !view.voice.enabled;
                        view.voice.pause();
                        if !view.voice.enabled
                            && matches!(
                                view.recording.as_ref().map(|r| &r.destination),
                                Some(RecordingDestination::Voice(_))
                            )
                        {
                            view.cancel_recording(cx);
                        }
                        view.status.clear();
                        cx.notify();
                    })),
            )
    }

    pub(super) fn poll_voice(&mut self, cx: &mut Context<Self>) {
        if !self.voice.enabled {
            return;
        }
        if self
            .voice
            .last_check
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.voice.last_check = Some(Instant::now());
            if locked() {
                self.voice.pause();
                self.voice.enabled = false;
                if matches!(
                    self.recording.as_ref().map(|r| &r.destination),
                    Some(RecordingDestination::Voice(_))
                ) {
                    self.cancel_recording(cx);
                }
                self.status = "已锁屏，免手监听已关闭。".into();
                cx.notify();
                return;
            }
            let modified = config::Config::config_path()
                .metadata()
                .and_then(|m| m.modified())
                .ok();
            if modified != self.voice.config_time {
                self.voice.config_time = modified;
                if self.voice.reconnect.is_some() {
                    self.voice.pause();
                }
                self.voice.listener = None;
            }
        }
        #[cfg(target_os = "macos")]
        if self
            .voice
            .pending
            .as_ref()
            .is_some_and(|(target, text, time)| {
                hotkey::escape_pressed() || !still_valid(text, target.snapshot(), time.elapsed())
            })
        {
            self.voice.pending = None;
            cx.notify();
        }
        if self.voice.finishing && hotkey::escape_pressed() {
            self.voice.pause();
        }
        if let Some(recording) = &mut self.recording {
            let RecordingDestination::Voice(turn) = &mut recording.destination else {
                return;
            };
            match turn.tick(&recording.recorder) {
                Ok(Signal::Cancel) => self.cancel_recording(cx),
                Ok(Signal::Stop) => self.stop_recording(cx),
                Ok(Signal::Continue) => {
                    if turn.live() {
                        let text = turn.partial();
                        if text != recording.preview.text {
                            recording.preview.text = text;
                            cx.notify();
                        }
                    }
                }
                Err(e) => {
                    self.cancel_recording(cx);
                    self.status = e;
                    cx.notify();
                }
            }
            return;
        }
        if self.transcribing
            || self.unsaved.is_some()
            || self.recognition_model_busy()
            || self.playback.is_some()
            || self.diagnostics.checking
        {
            self.voice.listener = None;
            return;
        }
        if let Some(listener) = &mut self.voice.listener {
            if listener.stalled() {
                if listener.follows_default() {
                    self.status = if self.voice.stalled_default(Instant::now()) {
                        "默认麦克风未响应，正在重新连接。"
                    } else {
                        "默认麦克风持续无响应，已关闭监听。"
                    }
                    .into();
                } else {
                    self.voice.pause();
                    self.voice.enabled = false;
                    self.status = "指定的麦克风未响应，请检查设备并重新开启监听。".into();
                }
                cx.notify();
                return;
            }
            let before = listener.rescue_status();
            let prefix = listener.poll();
            if prefix.is_some()
                || self
                    .voice
                    .reconnect
                    .as_ref()
                    .and_then(|retry| retry.opened)
                    .is_some_and(|opened| opened.elapsed() >= Duration::from_secs(5))
            {
                self.voice.reconnect = None;
            }
            if before != listener.rescue_status() {
                cx.notify();
            }
            if let Some(prefix) = prefix {
                #[cfg(target_os = "macos")]
                if matches!(Target::capture(),Err(e) if e==mac_dictation::SECURE) {
                    self.voice.pending = None;
                    self.status = mac_dictation::SECURE.into();
                    cx.notify();
                    return;
                }
                #[cfg(windows)]
                if locked() || dictation_target::password_focused() {
                    self.status = "锁屏或密码输入框已阻止语音操作。".into();
                    cx.notify();
                    return;
                }
                let draft = drafts::new_path();
                let (recorder, turn) = self
                    .voice
                    .listener
                    .take()
                    .unwrap()
                    .begin(draft.clone(), &prefix);
                #[cfg(target_os = "macos")]
                {
                    self.mac_delivery = None;
                    self.mac_delivery_generation = uuid::Uuid::new_v4();
                }
                self.recording = Some(Recording {
                    recorder,
                    draft,
                    destination: RecordingDestination::Voice(Box::new(turn)),
                    preview_enabled: true,
                    preview_pending: None,
                    preview: LivePreview::default(),
                    generation: uuid::Uuid::new_v4(),
                    escape_down: hotkey::escape_pressed(),
                    #[cfg(windows)]
                    delivery_issue: None,
                });
                self.status.clear();
                self.show_recording_overlay(cx);
                cx.notify();
            }
        } else if !self.voice.opening && !self.voice.waiting_for_mic(Instant::now()) {
            self.voice.opening = true;
            let generation = self.voice.generation;
            let verify = speaky_core::speaker::enrolled() && !self.voice.speaker_bypass;
            let rescue = self.voice.rescue;
            let task = cx.background_spawn(async move { Listener::open(verify, rescue) });
            cx.spawn(async move |entity, cx| {
                let result = task.await;
                let _ = entity.update(cx, |v, cx| {
                    v.voice.opening = false;
                    if v.voice.generation != generation {
                        return;
                    }
                    match result {
                        Ok(listener) => {
                            if let Some(retry) = &mut v.voice.reconnect {
                                retry.opened = Some(Instant::now());
                                v.status = "已重新连接默认麦克风。".into();
                            }
                            v.voice.listener = Some(listener);
                        }
                        Err(e) => {
                            let reconnecting = v.voice.reconnect.is_some();
                            v.status = if v.voice.failed_to_open(Instant::now()) {
                                "等待系统默认麦克风就绪，稍后自动重试。".into()
                            } else if reconnecting {
                                format!("重连失败，已关闭监听。{e}")
                            } else {
                                e
                            };
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn complete_voice(&mut self, turn: Turn, draft: PathBuf, cx: &mut Context<Self>) {
        let target = self.mac_delivery.take();
        let generation = self.voice.generation;
        self.transcribing = true;
        self.voice.finishing = true;
        let task = cx.background_spawn(async move {
            let result = turn.finish(&draft);
            (draft, result)
        });
        cx.spawn(async move |entity, cx| {
            let (draft, result) = task.await;
            let _ = entity.update(cx, |v, cx| {
                v.transcribing = false;
                v.voice.finishing = false;
                v.finalizing_preview.clear();
                v.saved_recording = None;
                let prior = v.voice.pending.take();
                v.status = if generation != v.voice.generation
                    || !v.voice.enabled
                    || hotkey::escape_pressed()
                    || mac_dictation::locked()
                {
                    "已取消写入，录音已保存。".into()
                } else {
                    if matches!(&result, Err(e) if e == speaky_core::hands_free::UNCONFIRMED_END) {
                        let _ =
                            clipboard_notice::notify(cx, speaky_core::hands_free::UNCONFIRMED_END);
                    }
                    result
                        .and_then(|(action, notice)| {
                            let target = target.unwrap_or(Ok(None));
                            if matches!(Target::capture(),Err(e) if e==mac_dictation::SECURE) {
                                return Err(mac_dictation::SECURE.into());
                            }
                            if action == Action::Cancel {
                                return Ok("已取消。".into());
                            }
                            if let Action::Text(text) = action {
                                v.result = Some((history::Target::Draft(draft), text.clone()));
                                if matches!(&target,Err(e) if e==mac_dictation::SECURE) {
                                    return Err(mac_dictation::SECURE.into());
                                }
                                match target
                                    .and_then(|t| t.ok_or("没有可写输入框".into()))
                                    .and_then(|t| t.insert(&text, v.mac_delivery_generation, cx))
                                {
                                    Ok(msg) => return Ok(format!("{notice}{msg}")),
                                    Err(error) => {
                                        if error == mac_dictation::SECURE {
                                            return Err(error);
                                        }
                                        v.clipboard_fallback(&text, cx);
                                        return Ok(format!("{error} {}", v.status));
                                    }
                                }
                            }
                            let target = target?.ok_or("请选择可写输入框。")?;
                            let key = match action {
                                Action::Copy => Some('c'),
                                Action::Paste => Some('v'),
                                Action::Undo => Some('z'),
                                Action::SelectAll => Some('a'),
                                Action::Submit => {
                                    let value = target.snapshot()?;
                                    let prompt = "请在 20 秒内说「卡巴斯基，确认提交，卡巴斯基」";
                                    clipboard_notice::notify(cx, prompt)?;
                                    v.voice.pending = Some((target, value, Instant::now()));
                                    return Ok(prompt.into());
                                }
                                Action::Confirm => {
                                    let (original, value, time) =
                                        prior.ok_or("没有待确认的提交。")?;
                                    if !still_valid(&value, original.snapshot(), time.elapsed()) {
                                        return Err("提交已过期。".into());
                                    }
                                    None
                                }
                                _ => unreachable!(),
                            };
                            target.press(key)?;
                            Ok("已执行语音操作。".into())
                        })
                        .unwrap_or_else(|e| e)
                };
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(target_os = "macos")]
fn still_valid(expected: &str, current: Result<String, String>, elapsed: Duration) -> bool {
    elapsed <= Duration::from_secs(20) && current.as_deref() == Ok(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_input_reconnect_is_delayed_and_bounded() {
        let mut voice = Voice {
            enabled: true,
            ..Default::default()
        };
        let mut now = Instant::now();
        voice.reconnect_default(now);
        assert!(!voice.waiting_for_mic(now));
        for delay in [1, 2, 4, 8] {
            assert!(voice.failed_to_open(now));
            assert!(voice.enabled);
            now += Duration::from_secs(delay);
            assert!(voice.waiting_for_mic(now - Duration::from_millis(1)));
            assert!(!voice.waiting_for_mic(now));
        }
        assert!(!voice.failed_to_open(now));
        assert!(!voice.enabled);
        assert!(voice.reconnect.is_none());
    }

    #[test]
    fn a_flapping_device_cannot_trigger_unlimited_reopens() {
        let mut now = Instant::now();
        let mut voice = Voice {
            enabled: true,
            ..Default::default()
        };
        assert!(voice.stalled_default(now));
        for delay in [1, 2, 4, 8] {
            voice.reconnect.as_mut().unwrap().opened = Some(now);
            now += Duration::from_secs(3);
            assert!(voice.stalled_default(now));
            assert!(voice.waiting_for_mic(now));
            now += Duration::from_secs(delay);
            assert!(!voice.waiting_for_mic(now));
        }
        assert!(!voice.stalled_default(now));
        assert!(!voice.enabled);
    }

    #[test]
    fn pausing_cancels_pending_and_in_flight_reconnects() {
        let now = Instant::now();
        let mut voice = Voice {
            enabled: true,
            ..Default::default()
        };
        voice.reconnect_default(now);
        let opening = voice.generation;
        assert!(voice.failed_to_open(now));
        voice.pause();
        assert_ne!(opening, voice.generation);
        assert!(!voice.waiting_for_mic(now));
        assert!(!voice.failed_to_open(now), "fresh opens must not retry");
        assert!(!voice.enabled);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn confirmation_is_bound_to_field_value_and_time() {
        let now = Duration::from_secs(1);
        assert!(still_valid("draft", Ok("draft".into()), now));
        assert!(!still_valid("draft", Err("焦点已改变".into()), now));
        assert!(!still_valid("draft", Ok("changed".into()), now));
        assert!(!still_valid(
            "draft",
            Ok("draft".into()),
            Duration::from_secs(21)
        ));
    }
}

//! Studio controls and short, local-only observations for the operator.
//! Passive output enumeration only; rendering does not start capture or speech.
use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Page {
    #[default]
    Basic,
    Audio,
    Advanced,
}

#[derive(Default)]
pub(super) struct Studio {
    pub page: Page,
    pub console_open: bool,
    pub block_audio_starts: bool,
    jump_to_voice_test: bool,
    pub output_inventory_at: Option<SystemTime>,
    pub output_inventory_automatic: bool,
    output_refresh: output_refresh::OutputRefresh,
    pub input_inventory_at: Option<SystemTime>,
    pub preset_save_failed: bool,
    pub last_stt_failure: Option<&'static str>,
    active: Option<VoiceTarget>,
    last: Option<SpeechReceipt>,
    last_success: Option<VoiceTarget>,
    success_at: Option<SystemTime>,
    last_tick: Option<SystemTime>,
    resume_notice: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VoiceTarget {
    route: TtsRoute,
    fingerprint: u64,
}

impl VoiceTarget {
    fn capture(settings: &AppSettings) -> Self {
        use std::hash::{Hash, Hasher};
        let route = TtsRoute::from_settings(settings);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tts_probe_target_fingerprint(settings, route).hash(&mut hasher);
        settings.tts_output_device_id.hash(&mut hasher);
        // Hash only the selected voice. Do not persist IDs or device names.
        match route {
            TtsRoute::MacOsSay => settings.voice.hash(&mut hasher),
            TtsRoute::VoicevoxLocal => settings.voicevox_speaker.hash(&mut hasher),
            TtsRoute::MlxAudioLocal => settings.mlx_audio_voice.hash(&mut hasher),
            TtsRoute::IrodoriLocal => settings.irodori_tts_voice.hash(&mut hasher),
            TtsRoute::OpenAiSpeechApi | TtsRoute::OpenAiRealtime => settings.openai_tts_voice.hash(&mut hasher),
        }
        Self { route, fingerprint: hasher.finish() }
    }
}

#[derive(Clone, Copy)]
struct SpeechReceipt {
    target: VoiceTarget,
    at: SystemTime,
    outcome: &'static str,
    category: &'static str,
}

impl Studio {
    pub(super) fn start_speech(&mut self, settings: &AppSettings) {
        self.active = Some(VoiceTarget::capture(settings));
    }

    pub(super) fn finish_speech(&mut self, result: Option<&Result<(), SpeechFailure>>) {
        let Some(target) = self.active.take() else { return };
        let at = SystemTime::now();
        let (outcome, category) = match result {
            Some(Ok(())) => {
                self.last_success = Some(target);
                self.success_at = Some(at);
                ("合成・再生処理完了", "completed")
            }
            Some(Err(SpeechFailure::Cancelled(remote))) => ("中止", remote.map_or("cancelled", tts_failure::RemoteStop::code)),
            Some(Err(SpeechFailure::Failed(message))) => {
                let stage = match classify_speech_failure_stage(message) {
                    "setup" => "準備失敗",
                    "playback" => "出力失敗",
                    _ => "合成失敗",
                };
                (stage, classify_speech_failure_category(message))
            }
            None => ("処理応答なし", "worker_disconnected"),
        };
        self.last = Some(SpeechReceipt { target, at, outcome, category });
    }
}

// A stall or system sleep can leave old probes visible. Use wall time here:
// the monotonic clock may pause while a Mac is asleep. Do not reconnect.
pub(super) fn check_interruption(state: &mut ChatState, now: SystemTime) {
    let previous = state.studio.last_tick.replace(now);
    if !previous.is_some_and(|last| now.duration_since(last).map_or(true, |gap| gap >= Duration::from_secs(30))) {
        return;
    }
    state.studio.resume_notice = true;
    state.studio.input_inventory_at = None;
    state.studio.output_inventory_at = None;
    // A worker started before the gap may already have queued an obsolete
    // inventory. Detach only the list receivers; no device or capture is opened.
    state.microphone_devices_pending = None;
    state.tts_output_devices_pending = None;
    state.studio.output_inventory_automatic = false;
    state.studio.output_refresh.invalidate();
    state.microphone_devices_error = None;
    state.tts_output_devices_error = None;
    state.tts_probe = None;
    state.tts_output_devices.clear();
    state.tts_output_devices_loaded = false;
    state.microphone_devices.clear();
    state.microphone_devices_truncated = false;
}

fn age(at: Option<SystemTime>) -> String {
    match at.and_then(|time| time.elapsed().ok()) {
        Some(past) if past.as_secs() < 60 => format!("{}秒前", past.as_secs()),
        Some(past) => format!("{}分前", past.as_secs() / 60),
        None => "未確認".to_owned(),
    }
}

pub(super) fn build_label() -> &'static str {
    option_env!("AIVTUBER_BUILD_ID").filter(|id| !id.is_empty()).unwrap_or("開発版・IDなし")
}

pub(super) fn syphon_label() -> &'static str {
    if cfg!(all(target_os = "macos", feature = "syphon")) {
        "Syphon対応"
    } else {
        "Syphonなし・ローカル表示のみ"
    }
}

fn voice_label(settings: &AppSettings) -> String {
    let voice = match settings.tts_backend {
        TtsBackend::MacOs if settings.voice.trim().is_empty() => "自動選択".to_owned(),
        TtsBackend::MacOs => bounded_profile_label(&settings.voice, 36),
        TtsBackend::Voicevox => format!("話者ID {}", settings.voicevox_speaker),
        TtsBackend::MlxAudio => bounded_profile_label(&settings.mlx_audio_voice, 36),
        TtsBackend::Irodori => bounded_profile_label(&settings.irodori_tts_voice, 36),
        TtsBackend::OpenAi => bounded_profile_label(&settings.openai_tts_voice, 36),
    };
    format!("{} · {voice}", TtsRoute::from_settings(settings).label())
}

pub(super) fn refresh_selected_output(
    state: &mut ChatState,
    settings: &AppSettings,
    idle_and_visible: bool,
) {
    if state.studio.output_refresh.should_start(
        Instant::now(),
        settings.tts_output_device_id.is_some(),
        idle_and_visible && cfg!(target_os = "macos"),
        state.tts_output_devices_pending.is_some(),
    ) {
        state.studio.output_inventory_automatic = true;
        state.tts_output_devices_pending = Some(Mutex::new(start_tts_output_device_enumeration()));
    }
}

fn output_label(settings: &AppSettings, state: &ChatState) -> String {
    let tr = |ja, en| settings.ui_language.text(ja, en);
    let Some(id) = settings.tts_output_device_id.as_ref() else {
        return tr("システム既定（発話開始時に決定）", "System default (resolved at playback)").to_owned();
    };
    if state.tts_output_devices_pending.is_some() && !state.studio.output_inventory_automatic {
        return tr("保存済みの出力（一覧確認中）", "Saved output (checking)").to_owned();
    }
    if let Some(device) = state.tts_output_devices.iter().find(|device| &device.id == id) {
        return bounded_profile_label(&device.label, 50);
    }
    if state.tts_output_devices_error.is_some() {
        tr("保存済みの出力（一覧取得に失敗）", "Saved output (could not list devices)").to_owned()
    } else if state.tts_output_devices_loaded {
        tr("選択した出力（未接続・接続後に自動更新）", "Selected output (disconnected; refreshes on reconnect)").to_owned()
    } else {
        tr("保存済みの出力（未確認）", "Saved output (not checked)").to_owned()
    }
}

pub(super) fn device_selectors(
    ui: &mut egui::Ui,
    settings: &mut AppSettings,
    state: &mut ChatState,
    pending_preset: bool,
    input: bool,
) {
    let language = settings.ui_language;
    let tr = |ja, en| language.text(ja, en);
    let busy = !chat_turn_available(state, pending_preset);
    let pending = if input {state.microphone_devices_pending.is_some()} else {state.tts_output_devices_pending.is_some()};
    let checked = if input {state.studio.input_inventory_at} else {state.studio.output_inventory_at};
    let name = if input {tr("マイク入力", "Microphone input")} else {tr("発話の出力", "Speech output")};
    let label = if input {selected_microphone_label(settings, state)} else {output_label(settings, state)};
    ui.horizontal_wrapped(|ui| {
        ui.strong(name);
        let button = if input { tr("入力一覧を確認", "List input devices") } else { tr("出力一覧を確認", "List output devices") };
        if ui.add_enabled(!busy && !pending, egui::Button::new(button)).clicked() {
            if input {
                state.microphone_devices_error = None;
                state.microphone_devices_pending = Some(Mutex::new(start_microphone_device_enumeration()));
            } else {
                state.tts_output_devices_error = None;
                state.studio.output_inventory_automatic = false;
                state.studio.output_refresh.mark_started(Instant::now());
                state.tts_output_devices_pending = Some(Mutex::new(start_tts_output_device_enumeration()));
            }
            state.status = format!("{name}の一覧を確認しています…");
        }
        if pending {
            ui.small(tr("取得中…", "Checking…"));
        } else {
            ui.small(format!("一覧取得　{}", age(checked)));
        }
    });
    ui.add_enabled_ui(!busy && (!pending || (!input && state.studio.output_inventory_automatic)), |ui| {
        egui::ComboBox::from_id_salt(("studio-device", input))
            .width(ui.available_width().clamp(96.0, 370.0))
            .selected_text(label)
            .show_ui(ui, |ui| {
                if input {
                    ui.selectable_value(&mut settings.microphone_device_id, None, tr("システム既定の入力", "Default input"));
                    for device in &state.microphone_devices {
                        ui.selectable_value(&mut settings.microphone_device_id, Some(device.id.clone()), &device.label);
                    }
                } else {
                    ui.selectable_value(&mut settings.tts_output_device_id, None, tr("システム既定の出力", "Default output"));
                    for device in &state.tts_output_devices {
                        ui.selectable_value(&mut settings.tts_output_device_id, Some(device.id.clone()), &device.label);
                    }
                }
            });
    });
    let error = if input {&state.microphone_devices_error} else {&state.tts_output_devices_error};
    if let Some(message) = error {
        ui.colored_label(egui::Color32::LIGHT_RED, format!("一覧取得失敗　{message}"));
    } else if input && state.microphone_devices_truncated {
        ui.small("入力候補の上限64件に達しました。一覧にない機器があります。");
    } else if input && checked.is_none() {
        ui.small(tr("一覧は自動取得しません。入力の確認は録音や音量測定と別です。", "Listing input devices does not record audio or measure volume."));
    } else if !input && state.tts_output_devices_loaded && state.tts_output_devices.is_empty() {
        ui.small("出力候補がありません。機器を接続して一覧を再取得してください。");
    }
}

pub(super) fn probe_label(settings: &AppSettings, state: &ChatState) -> String {
    let route = TtsRoute::from_settings(settings);
    if route == TtsRoute::MacOsSay {
        return "macOS音声はサーバー確認の対象外".to_owned();
    }
    if route == TtsRoute::OpenAiRealtime {
        return "Realtimeは事前の生成確認なし。テスト時も外部通信・課金の可能性あり".into();
    }
    let probe = state.tts_probe.map(|record| record.current_state(settings)).unwrap_or_default();
    format!("直近のサーバー・モデル確認　{}", probe.label())
}

pub(super) fn voice_summary(ui: &mut egui::Ui, settings: &AppSettings, state: &ChatState) {
    let tr = |ja, en| settings.ui_language.text(ja, en);
    ui.strong(format!("{}: {}", tr("次の発話", "Next speech"), voice_label(settings)));
    if let Some(profile) = settings.persona_profiles.iter().find(|item| item.id == settings.active_persona_profile_id) {
        let registered = profile.tts.as_ref().map_or_else(|| "未登録".into(), |tts| {
            format!("{} · {}", tts.backend.label(), tts.persona_voice_label())
        });
        ui.small(format!("{}: {registered}", tr("プロフィール登録", "Profile voice")));
    }
    ui.small(probe_label(settings, state));
    if let Some(active) = state.speech_route {
        ui.label(format!("処理中　{}", active.label()));
    }
    let current = VoiceTarget::capture(settings);
    if let Some(receipt) = state.studio.last {
        let scope = if receipt.target == current { "選択中の経路" } else { "以前の経路" };
        ui.small(format!("直近の処理　{} · {scope} · {} · {}", receipt.target.route.label(), receipt.outcome, age(Some(receipt.at))));
        if !matches!(receipt.category, "completed" | "cancelled" | "cancelled_observed" | "sent_ack_unknown" | "send_unconfirmed") {
            let last_success = if state.studio.last_success == Some(current) { age(state.studio.success_at) } else { "記録なし".into() };
            ui.small(format!("選択中の経路の直近の処理完了　{last_success}。音声設定と機器一覧を確認してから、手動で再テストしてください。"));
        }
    }
    ui.small(tr("接続確認は機器や話者を含みません。処理完了後に耳で音を確認してください。", "Connection checks do not verify devices or speakers. Listen after playback to confirm audio."));
}

pub(super) fn shareable_summary(state: &ChatState) -> String {
    // Avoid serializing the settings, status strings, provider text or paths.
    let (route, last) = state.studio.last.map_or(("none", "unverified"), |entry| (entry.target.route.telemetry_id(), entry.category));
    format!(
        "AIVTuber {}  build={}  syphon={}  last_tts={}  result={}  last_stt_error={}",
        env!("CARGO_PKG_VERSION"), build_label(), cfg!(all(target_os="macos", feature="syphon")),
        route, last, state.studio.last_stt_failure.unwrap_or("none"),
    )
}

pub(super) fn resume_notice(ui: &mut egui::Ui, studio: &mut Studio) {
    if studio.resume_notice {
        ui.group(|ui| {
            ui.label("画面更新の中断を検出しました。入出力機器、音声サーバー、OBSの受信を再確認してください。");
            if ui.button("案内を閉じる").clicked() {
                studio.resume_notice = false;
            }
        });
    }
}

/// Navigation only. Playback remains behind the existing diagnostic control.
pub(super) fn chat_audio_shortcut(ui: &mut egui::Ui, studio: &mut Studio, history_label: String, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    let mut open_test = false;
    ui.horizontal_wrapped(|ui| {
        let shortcut = ui.button(tr("音声テストへ", "Voice test")).on_hover_text(tr("右クリックでも音声メニューを開けます。開くだけでは再生しません。", "Right-click for voice options. Opening the menu does not play audio."));
        let history = ui.add(egui::Label::new(egui::RichText::new(history_label).small())
            .selectable(false)
            .sense(egui::Sense::click()));
        open_test = shortcut.clicked();
        // Use just one anchor per click; never attach a menu to the text input
        // or the avatar viewport (which owns camera actions).
        let anchor = if history.secondary_clicked() || history.context_menu_opened() {
            &history
        } else {
            &shortcut
        };
        anchor.context_menu(|ui| {
            if ui.button(tr("音声をテストする場所を開く", "Open voice test")).clicked() {
                open_test = true;
                ui.close();
            }
        });
    });
    if open_test {
        studio.page = Page::Audio;
        studio.jump_to_voice_test = true;
        ui.ctx().request_repaint();
    }
}

pub(super) fn test_voice(
    ui: &mut egui::Ui,
    state: &mut ChatState,
    settings: &AppSettings,
    pending_preset: bool,
    stop_requested: bool,
    app_events: &mut MessageWriter<AppEvent>,
) {
    let probe_running = state.microphone_probe_pending.is_some();
    let probe_guard_elapsed_ms = state
        .microphone_probe_finished_at
        .map(|finished_at| finished_at.elapsed().as_millis() as u64);
    let probe_guard_active = audio_probe_guard_active(state);
    let test_button = ui.add_enabled(
        !stop_requested && can_start_voice_diagnostic(state, pending_preset),
        egui::Button::new(if settings.tts_backend == TtsBackend::OpenAi { settings.ui_language.text("外部APIで音声をテスト（有料）", "Test voice via external API (may cost money)") } else { settings.ui_language.text("音声をテスト", "Test voice") }),
    );
    if std::mem::take(&mut state.studio.jump_to_voice_test) {
        test_button.scroll_to_me(Some(egui::Align::Center));
    }
    if state.audio_muted {
        ui.small("音声ミュート中はTTSテストを開始できません。");
    }
    if probe_running {
        ui.small("入力レベル確認中は、誤再生防止のためテスト音声を開始できません。");
    } else if let Some(elapsed_ms) =
        probe_guard_elapsed_ms.filter(|elapsed_ms| *elapsed_ms < 4_000)
    {
        let remaining_seconds = 4_000_u64
            .saturating_sub(elapsed_ms)
            .div_ceil(1_000);
        ui.small(format!(
            "誤再生防止のため、音声テストはあと約{remaining_seconds}秒後に利用できます。"
        ));
    }
    if test_button.clicked() {
        let (primary_released, space_or_enter) = ui.ctx().input(|input| {
            (
                input.pointer.primary_released(),
                input.key_pressed(egui::Key::Space)
                    || input.key_pressed(egui::Key::Enter),
            )
        });
        let clicked_by_primary =
            test_button.clicked_by(egui::PointerButton::Primary);
        let has_focus = test_button.has_focus();
        if probe_guard_active {
            app_events.write(AppEvent::new(
                "info",
                "tts",
                "test_suppressed_by_probe_guard",
                serde_json::json!({
                    "probe_active": probe_running,
                    "since_probe_finished_ms": probe_guard_elapsed_ms,
                    "clicked_by_primary": clicked_by_primary,
                    "primary_released": primary_released,
                    "space_or_enter": space_or_enter,
                    "has_focus": has_focus,
                    "input_flags_are_correlational_only": true,
                }),
                "入力レベル確認ガードによりTTSテストを抑止しました",
            ));
            state.status = if probe_running {
                "入力レベル確認中のため、TTSテストを開始しません。".to_owned()
            } else {
                "入力レベル確認の完了後4秒間は、TTSテストを開始しません。".to_owned()
            };
        } else if state.pending.is_none()
            && state.speech_pending.is_none()
            && !pending_preset && !stop_requested
        {
            let speech_text = "日本語の読み上げを確認しています。";
            let text_characters = speech_text.chars().count();
            state.status = "音声テストの準備中…".to_owned();
            state.speech_started_at = Some(Instant::now());
            state.studio.start_speech(settings);
            state.speech_playback_announced = false;
            state.speech_backend = Some(settings.tts_backend);
            state.speech_route = Some(TtsRoute::from_settings(settings));
            state.speech_text_characters = Some(text_characters);
            app_events.write(AppEvent::new(
                "info",
                "tts",
                "test_started",
                serde_json::json!({
                    "backend": settings.tts_backend.label(),
                    "backend_route_id": TtsRoute::from_settings(&settings).telemetry_id(),
                    "text_characters": text_characters,
                    "clicked_by_primary": clicked_by_primary,
                    "primary_released": primary_released,
                    "space_or_enter": space_or_enter,
                    "has_focus": has_focus,
                    "input_flags_are_correlational_only": true,
                }),
                "TTS単体テストを開始しました",
            ));
            let task = speak(
                speech_text.to_owned(),
                settings.clone(),
                state.speech_amplitude.clone(),
                state.speech_vowel.clone(),
                state.speech_playback_elapsed_ms.clone(),
            );
            state.speech_cancel_requested_at = None;
            state.speech_cancel_reason = None;
            state.speech_cancel = Some(task.cancel.clone());
            state.speech_pending = Some(Mutex::new(task.receiver));
        } else {
            state.status =
                "処理が完了してから音声テストを実行してください。".to_owned();
        }
    }
}

pub(super) fn send_scope(settings: &AppSettings) -> String {
    let language = settings.ui_language;
    let tr = |ja, en| language.text(ja, en);
    let target = match settings.llm_provider {
        LlmProvider::OpenAiCompatible => {
            let host = reqwest::Url::parse(settings.openai_compatible_url.trim()).ok()
                .and_then(|url| url.host_str().map(|host| bounded_profile_label(host, 100)))
                .unwrap_or_else(|| "接続先未確認".to_owned());
            format!("{} ({host})", tr("OpenAI互換API", "OpenAI-compatible API"))
        }
        LlmProvider::Ollama => tr("Ollama（ローカル）", "Ollama (configured endpoint)").to_owned(),
        LlmProvider::MlxLmServer => "MLX-LM / oMLX".to_owned(),
        LlmProvider::Candle => "Candle".to_owned(),
    };
    let tts = if settings.tts_backend == TtsBackend::OpenAi {
        "。読み上げ時は回答をOpenAIへ送り、料金が発生する場合があります"
    } else { "" };
    if language == UiLanguage::English {
        let notice = if settings.tts_backend == TtsBackend::OpenAi {
            " Speech sends the reply to OpenAI and may incur charges."
        } else { "" };
        format!("Transcription runs on this computer. Send or Enter forwards your message, relevant history, and persona to {target}.{notice}")
    } else {
        format!("文字起こしはこのMac内です。「送信」または入力欄のEnterで本文・対象履歴・人物設定を{target}へ送ります{tts}。")
    }
}

pub(super) fn obs_window_output_guide(ui: &mut egui::Ui) {
    ui.small("OBS側で「macOS画面キャプチャ → ウィンドウ」を選び、AIVTuberのウィンドウだけを指定します。デスクトップ全体は選ばないでください。");
    ui.small("Escで操作パネルを隠し、OBSでカーソル表示をオフにします。非公開プレビューで会話欄や操作画面が映っていないことを確認してください。");
    ui.small("映像と音声は別経路です。この画面からOBSの受信・録画・配信は操作しません。");
}

pub(super) fn output_button(ui: &mut egui::Ui, window: &mut DetachedDebuggerWindowState, language: UiLanguage) {
    if ui.button(language.text("配信出力・OBS", "Stream output / OBS")).clicked() {
        window.open_requested = window.window.is_none();
        window.close_requested = false;
        window.reveal_output = true;
    }
}

pub(super) fn setup_notice(ui: &mut egui::Ui, settings: &AppSettings, state: &ChatState) {
    if settings.whisper_model_path.trim().is_empty() {
        ui.small("マイクの文字起こしにはwhisper-cliと日本語モデルが必要です。音声設定でモデルを指定できます。文字入力だけでも使えます。");
    }
    if let Some(stage) = state.studio.last_stt_failure {
        ui.small(match stage {
            "model_configuration" | "model_file" => "音声設定で日本語モデルと保存場所を確認してください。",
            "whisper_cli" => "このMacからwhisper-cliを起動できるか確認してください。",
            "audio_capture" => "入力機器を選び直し、システム設定の「プライバシーとセキュリティ」→「マイク」を確認してください。再録音は手動です。",
            "no_signal" => "音声信号を検出できません。入力機器、ミュート、音量を確認し、音声設定でレベルを確認してください。",
            "transcription" => "認識結果を得られません。使用言語とモデル、入力レベルを確認してください。",
            "cleanup" => "一時音声の削除を確認できません。再録音前に保存先を確認してください。",
            _ => "文字起こしの案内を確認してから再試行してください。",
        });
    }
}

pub(super) fn stop_controls(ui: &mut egui::Ui, state: &ChatState, bgm: &BgmState, language: UiLanguage) -> (egui::Response, bool) {
    let tr = |ja, en| language.text(ja, en);
    let result = ui.horizontal_wrapped(|ui| {
        let stop = ui.add_sized([110., 30.], egui::Button::new(egui::RichText::new(tr("緊急音声停止", "Stop audio")).strong()))
            .on_hover_text(tr("入力中も使えます。現在の発話・BGMと回答待ちの読み上げを停止します。", "Stops current speech, background music, and pending speech. Works while typing."));
        let toggle = ui.add_sized([112., 30.], egui::Button::new(if state.audio_muted { tr("ミュート解除", "Unmute") } else { tr("ミュート固定", "Keep muted") }))
            .on_hover_text(tr("発話とBGMを停止し、新しい出力を止めます。次回起動の設定にも保存します。", "Stops audio and prevents new playback. Saves the mute preference for next launch."));
        (stop, toggle.clicked())
    }).inner;
    ui.small(if state.audio_muted { tr("ミュート中 · 新しい発話とBGMを停止", "Muted: no new speech or background music") } else {
        tr("緊急停止は今回のみ。新しい音声も止めるにはミュート固定。", "Stop affects current playback only. Keep muted also blocks new audio.")
    });
    ui.horizontal_wrapped(|ui| {
        let now = Instant::now();
        if let Some(label) = state.emergency_speech_stop.label(now) {
            ui.small(format!("前回の発話停止　{label}"));
        }
        if let Some(label) = bgm.emergency_bgm_stop.label(now) {
            ui.small(format!("前回のBGM停止　{label}"));
        }
    });
    result
}

pub(super) fn basic_audio(
    ui: &mut egui::Ui,
    settings: &mut AppSettings,
    state: &mut ChatState,
    pending_preset: bool,
    stop_requested: bool,
    app_events: &mut MessageWriter<AppEvent>,
) {
    ui.separator();
    voice_summary(ui, settings, state);
    device_selectors(ui, settings, state, pending_preset, false);
    test_voice(ui, state, settings, pending_preset, stop_requested, app_events);
    ui.small("BGMはmacOS既定出力を使用します。発話先を変えてもBGMとマイクは変わりません。");
    device_selectors(ui, settings, state, pending_preset, true);
    ui.small("選択した出力は接続後に一覧を自動更新します。機器は切り替えず、失敗した発話は再生しません。マイク入力一覧は手動更新です。");
    ui.small(syphon_label());
    setup_notice(ui, settings, state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn receipt_stays_with_the_launched_voice_and_never_shares_text_or_devices() {
        let mut settings = AppSettings::default();
        settings.voice = "fixture-voice".to_owned();
        settings.tts_output_device_id = Some("fixture-device".to_owned());
        let mut state = ChatState { status: "fixture-status".into(), draft: "fixture-draft".into(), ..Default::default() };
        state.studio.start_speech(&settings);
        settings.voice = "new-choice".to_owned();
        state.studio.finish_speech(Some(&Ok(())));
        assert_ne!(state.studio.last_success, Some(VoiceTarget::capture(&settings)));
        state.studio.start_speech(&settings);
        state.studio.finish_speech(Some(&Err(SpeechFailure::Failed("fixture-provider".to_owned()))));
        let summary = shareable_summary(&state);
        assert!(!summary.contains("fixture") && summary.contains("last_tts=macos_say"));
        assert_eq!(state.studio.last.unwrap().outcome, "合成失敗");
        settings.tts_output_device_id = None;
        assert_ne!(state.studio.last.unwrap().target, VoiceTarget::capture(&settings));
    }

    #[test]
    fn idle_gap_invalidates_availability_without_reopening_or_losing_device_choice() {
        let settings = AppSettings { tts_backend: TtsBackend::MlxAudio, tts_output_device_id: Some("saved".into()), ..Default::default() };
        let mut state = ChatState::default();
        let now = SystemTime::now();
        state.tts_probe = Some(TtsProbeRecord::for_settings(&settings, TtsProbeState::ModelMissing));
        assert!(probe_label(&settings, &state).contains("確認できず"));
        state.tts_output_devices.push(AudioOutputDeviceChoice { id: "saved".into(), label: "sample".into() });
        assert_eq!(output_label(&settings, &state), "sample");
        let (input_sender, input_receiver) = mpsc::channel();
        let (output_sender, output_receiver) = mpsc::channel();
        input_sender.send(Err("fixture-old-input".into())).unwrap();
        output_sender.send(Err("fixture-old-output".into())).unwrap();
        state.microphone_devices_pending = Some(Mutex::new(input_receiver));
        state.tts_output_devices_pending = Some(Mutex::new(output_receiver));
        check_interruption(&mut state, now);
        check_interruption(&mut state, now + Duration::from_secs(35));
        monitor_microphone_device_enumeration(&mut state);
        monitor_tts_output_device_enumeration(&mut state);
        assert!(state.microphone_devices_error.is_none() && state.tts_output_devices_error.is_none());
        assert!(state.studio.resume_notice);
        assert!(state.tts_probe.is_none() && state.tts_output_devices.is_empty());
        assert!(state.tts_output_devices_pending.is_none() && state.microphone_devices_pending.is_none());
        assert!(output_label(&settings, &state).contains("未確認"));
        assert!(state.speech_pending.is_none());
    }

    #[test]
    fn basic_controls_render_without_triggering_devices_and_stop_works_with_text_focus() {
        let mut app = App::new();
        app.add_message::<AppEvent>();
        app.world_mut().run_system_once(|mut events: MessageWriter<AppEvent>| {
            let context = egui::Context::default();
            context.enable_accesskit();
            let mut settings = AppSettings::default();
            let mut state = ChatState::default();
            let mut bgm = BgmState::default();
            let speech = Arc::new(AtomicBool::new(false));
            let music = Arc::new(AtomicBool::new(false));
            state.speech_cancel = Some(speech.clone());
            state.speech_pending = Some(Mutex::new(mpsc::channel().1));
            bgm.stop = Some(music.clone());
            bgm.result = Some(Mutex::new(mpsc::channel().1));
            let mut center = egui::Pos2::ZERO;
            let mut clicks = 0;
            for step in 0..3 {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(355., 460.))),
                    ..Default::default()
                };
                if step > 0 {
                    input.events.push(egui::Event::PointerMoved(center));
                    input.events.push(egui::Event::PointerButton {
                        pos: center, button: egui::PointerButton::Primary, pressed: step == 1,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let mut output = context.run_ui(input, |ui| {
                    let (stop, mute) = stop_controls(ui, &state, &bgm, UiLanguage::Japanese);
                    assert!(!mute);
                    assert!(ui.clip_rect().contains_rect(stop.rect));
                    center = stop.rect.center();
                    if stop.clicked() {
                        emergency_audio_stop(&mut state, &mut bgm, &mut events);
                        clicks += 1;
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let draft = ui.text_edit_singleline(&mut state.draft);
                        if step == 0 { draft.request_focus(); }
                        basic_audio(ui, &mut settings, &mut state, false, stop.clicked(), &mut events);
                    });
                });
                output.textures_delta.clear();
                assert!(output.platform_output.accesskit_update.is_some());
                if step == 0 { assert!(context.egui_wants_keyboard_input()); }
            }
            assert_eq!(clicks, 1);
            assert!(speech.load(Ordering::Acquire) && music.load(Ordering::Acquire));
            assert!(!state.audio_muted);
            assert!(state.tts_output_devices_pending.is_none() && state.microphone_devices_pending.is_none());
            assert!(state.stt_pending.is_none() && state.microphone_probe_pending.is_none());
        }).unwrap();
    }
}

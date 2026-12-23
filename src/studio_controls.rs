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

impl Page {
    pub(super) const ALL: [Self; 3] = [Self::Basic, Self::Audio, Self::Advanced];

    pub(super) fn key(self) -> &'static str {
        match self { Self::Basic => "general", Self::Audio => "audio", Self::Advanced => "advanced" }
    }

    pub(super) fn label(self, language: UiLanguage) -> &'static str {
        match self {
            Self::Basic => language.text("基本", "General"),
            Self::Audio => language.text("音声設定", "Audio"),
            Self::Advanced => language.text("詳細設定", "Advanced"),
        }
    }
}

#[derive(Default)]
pub(super) struct Studio {
    pub page: Page,
    settings_query: String,
    settings_origin: Option<(Page, f32)>,
    inspector_last_scroll: Option<(Page, f32)>,
    inspector_restore_scroll: Option<(Page, f32)>,
    inspector_section: Option<(Page, GuideStep)>,
    inspector_rendered_page: Option<Page>,
    inspector_bulk_action: Option<(Page, bool)>,
    pub settings_error_jump: bool,
    pub settings_save_target: Option<PathBuf>,
    pub settings_save_snapshot: Option<AppSettings>,
    pub console_open: bool,
    show_a11y_notice: Option<(String, ShowApplyOutcome, Instant)>,
    keyboard_show_selection: Option<KeyboardShowSelection>,
    expression_shortcut_draft: Option<ExpressionShortcutDraft>,
    expression_shortcut_undo: Option<ExpressionShortcutUndo>,
    pub block_audio_starts: bool,
    #[cfg(target_os = "macos")]
    pub global_stop_requested: Option<bool>,
    #[cfg(target_os = "macos")]
    pub global_stop_registered: bool,
    #[cfg(target_os = "macos")]
    pub global_stop_error: Option<macos_stop_hotkey::RegistrationError>,
    jump_to_voice_test: bool,
    pub guide_jump: Option<GuideStep>,
    guide_cursor: Option<GuideStep>,
    guide_return_step: Option<GuideStep>,
    guide_focus_step: Option<GuideStep>,
    guide_language: Option<UiLanguage>,
    guide_hidden: bool,
    guide_help_query: String,
    guide_route: GuideRoute,
    guide_tour: bool,
    preview_readings: String,
    preview_language: tts_test_cache::PreviewLanguage,
    paid_preview_approval: Option<PaidPreviewApproval>,
    last_preview_start: Option<Instant>,
    pub output_inventory_at: Option<SystemTime>,
    pub output_inventory_automatic: bool,
    #[cfg(target_os = "macos")]
    output_preview_pending: Option<Mutex<mpsc::Receiver<OutputPreview>>>,
    #[cfg(target_os = "macos")]
    output_preview: Option<OutputPreview>,
    #[cfg(target_os = "macos")]
    battery_support_counts: BatterySupportCounts,
    output_refresh: output_refresh::OutputRefresh,
    pub input_inventory_at: Option<Instant>,
    pub camera_inventory_stale: bool,
    pub preset_save_failed: bool,
    pub last_stt_failure: Option<&'static str>,
    pub share_review: Option<String>,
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
        super::SpeechOutputPolicy::capture(settings).hash(&mut hasher);
        // Hash only the selected voice. Do not persist IDs or device names.
        match route {
            TtsRoute::MacOsSay => settings.voice.hash(&mut hasher),
            TtsRoute::VoicevoxLocal => settings.voicevox_speaker.hash(&mut hasher),
            TtsRoute::MlxAudioLocal => settings.mlx_audio_voice.hash(&mut hasher),
            TtsRoute::IrodoriLocal => {
                settings.irodori_tts_voice.hash(&mut hasher);
                settings.irodori_tts_caption.hash(&mut hasher);
            }
            TtsRoute::OpenAiSpeechApi | TtsRoute::OpenAiRealtime => settings.openai_tts_voice.hash(&mut hasher),
        }
        Self { route, fingerprint: hasher.finish() }
    }
}

#[derive(Clone, Copy)]
struct SpeechReceipt {
    target: VoiceTarget,
    at: SystemTime,
    outcome: (&'static str, &'static str),
    category: &'static str,
}

impl Studio {
    fn invalidate_speech_observations(&mut self) {
        // Dropping the receipt's route does not stop a live worker. It prevents
        // an already-queued completion from proving fresh output after a gap.
        self.active = None;
        self.last = None;
        self.last_success = None;
        self.success_at = None;
    }

    pub(super) fn start_speech(&mut self, settings: &AppSettings) {
        self.active = Some(VoiceTarget::capture(settings));
    }

    #[cfg(test)]
    pub(super) fn last_speech_category(&self) -> Option<&'static str> {
        self.last.as_ref().map(|receipt| receipt.category)
    }

    pub(super) fn finish_speech_after_stop(&mut self) {
        let Some(target) = self.active.take() else { return };
        self.last = Some(SpeechReceipt {
            target,
            at: SystemTime::now(),
            outcome: ("停止要求後に処理終了（取消応答なし）", "Worker ended after Stop; no cancellation ack"),
            category: "ended_after_stop",
        });
    }

    pub(super) fn finish_speech(
        &mut self,
        result: Option<&Result<(), SpeechFailure>>,
        output_observed: bool,
    ) {
        let Some(target) = self.active.take() else { return };
        let at = SystemTime::now();
        let (outcome, category) = match result {
            Some(Ok(())) if output_observed => {
                self.last_success = Some(target);
                self.success_at = Some(at);
                (("アプリ側で音声出力を確認", "App observed audio output"), "completed")
            }
            Some(Ok(())) => (("処理応答あり・音声出力の確認なし", "Worker replied; audio output unverified"), "output_unobserved"),
            Some(Err(SpeechFailure::Cancelled(remote))) => (("中止", "Cancelled"), remote.map_or("cancelled", tts_failure::RemoteStop::code)),
            Some(Err(SpeechFailure::Failed(message))) => {
                let category = classify_speech_failure_category(message);
                let stage = match (classify_speech_failure_stage(message), category) {
                    ("setup", "local_model_not_ready") => ("指定モデル未確認（自動取得なし）", "Selected model unverified (no automatic download)"),
                    ("setup", _) => ("準備失敗", "Setup failed"),
                    ("playback", _) => ("出力失敗", "Output failed"),
                    _ => ("合成失敗", "Synthesis failed"),
                };
                (stage, category)
            }
            None => (("処理応答なし", "No worker reply"), "worker_disconnected"),
        };
        self.last = Some(SpeechReceipt { target, at, outcome, category });
    }
}

fn observation_gap(previous: Option<SystemTime>, now: SystemTime) -> bool {
    previous.is_some_and(|last| now.duration_since(last).map_or(true, |gap| gap >= Duration::from_secs(30)))
}

// A stall or system sleep can leave old probes visible. Use wall time here:
// the monotonic clock may pause while a Mac is asleep. Do not reconnect.
pub(super) fn check_interruption(state: &mut ChatState, now: SystemTime) {
    let previous = state.studio.last_tick.replace(now);
    if !observation_gap(previous, now) {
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
    #[cfg(target_os = "macos")]
    {
        state.studio.output_preview_pending = None;
        state.studio.output_preview = None;
    }
    state.studio.output_refresh.invalidate();
    state.microphone_devices_error = None;
    state.tts_output_devices_error = None;
    state.tts_probe = None;
    state.tts_output_devices.clear();
    state.tts_output_devices_loaded = false;
    state.microphone_devices.clear();
    state.microphone_devices_truncated = false;
    // Drop stale passive checks without touching live turns, capture workers,
    // or managed server processes. A reply/list arriving after the gap then
    // cannot be mistaken for fresh connection evidence.
    state.ollama_check_pending = None;
    state.ollama_available_models.clear();
    state.ollama_models_base_url = None;
    state.ollama_models_fetched_at = None;
    state.gemini_model_check_pending = None;
    state.gemini_available_models.clear();
    state.gemini_models_base_url = None;
    state.gemini_models_fetched_at = None;
    state.local_reply_evidence = Default::default();
    state.voicevox_styles_pending = None;
    state.voicevox_styles.clear();
    state.voicevox_styles_endpoint_fingerprint = None;
    state.voicevox_styles_request_fingerprint = None;
    state.mlx_audio_check_pending = None;
    state.irodori_tts_check_pending = None;
    if let Some(cancel) = state.irodori_server_readiness_cancel.take() {
        cancel.store(true, Ordering::Release);
    }
    state.openai_tts_model_check_pending = None;
    state.camera_devices_pending = None;
    state.camera_devices.clear();
    state.camera_devices_loaded = false;
    state.camera_devices_error = None;
    state.studio.camera_inventory_stale = true;
    state.studio.invalidate_speech_observations();
}

fn age(at: Option<SystemTime>, language: UiLanguage) -> String {
    age_elapsed(at.and_then(|time| time.elapsed().ok()), language)
}

fn age_elapsed(elapsed: Option<Duration>, language: UiLanguage) -> String {
    let Some(past) = elapsed else {
        return language.text("未確認", "Unverified").into();
    };
    let (value, ja, en) = if past.as_secs() < 60 {
        (past.as_secs(), "秒前", "s ago")
    } else {
        (past.as_secs() / 60, "分前", " min ago")
    };
    format!("{value}{}", language.text(ja, en))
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

pub(super) fn voice_label(settings: &AppSettings) -> String {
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
        settings.tts_output_device_id.is_some() || settings.bgm_output_device_id.is_some(),
        idle_and_visible && cfg!(target_os = "macos"),
        state.tts_output_devices_pending.is_some(),
    ) {
        state.studio.output_inventory_automatic = true;
        state.tts_output_devices_pending = Some(Mutex::new(start_tts_output_device_enumeration()));
    }
}

fn automatic_speech_output_label(language: UiLanguage) -> &'static str {
    language.text("自動（固定しない）", "Automatic (no fixed device)")
}

pub(super) fn output_label(settings: &AppSettings, state: &ChatState) -> String {
    let tr = |ja, en| settings.ui_language.text(ja, en);
    let Some(id) = settings.tts_output_device_id.as_ref() else {
        return automatic_speech_output_label(settings.ui_language).to_owned();
    };
    #[cfg(target_os = "macos")]
    if audio_output::parse_fixed_output_id(id).is_err() {
        return tr("保存済みの出力を読み取れません（選び直してください）", "Saved output is invalid (select it again)").to_owned();
    }
    if state.tts_output_devices_pending.is_some() && !state.studio.output_inventory_automatic {
        return tr("保存済みの出力（一覧確認中）", "Saved output (checking)").to_owned();
    }
    if let Some(device) = super::output_refresh::saved_output(&state.tts_output_devices, id) {
        return bounded_profile_label(&device.label, 50);
    }
    if state.tts_output_devices_error.is_some() {
        tr("保存済みの出力（一覧取得に失敗）", "Saved output (could not list devices)").to_owned()
    } else if state.tts_output_devices_loaded {
        tr("選択した出力（前回の一覧に見つからず）", "Selected output (not found in last list)").to_owned()
    } else {
        tr("保存済みの出力（未確認）", "Saved output (not checked)").to_owned()
    }
}

pub(super) fn requested_bgm_output_label(fixed:Option<&str>, state:&ChatState, language:UiLanguage)->String {
    fixed.map_or_else(|| language.text("システム既定","System default").to_owned(), |id| {
        output_refresh::saved_output(&state.tts_output_devices,id)
            .map_or_else(|| language.text("固定した機器名は未確認","Fixed device name unverified").to_owned(), |device| bounded_profile_label(&device.label,50))
    })
}

fn bgm_receipt_label(requested:&str, language:UiLanguage)->String {
    format!("{}: {requested}",language.text("BGMの出力先（今回の指定）","BGM output (requested for this play)"))
}

pub(super) fn bgm_requested_receipt(requested:&str, language:UiLanguage)->String {
    bgm_receipt_label(requested,language)
}

#[cfg(target_os = "macos")]
pub(super) fn bgm_output_selector(
    ui: &mut egui::Ui,
    selected: &mut Option<String>,
    state: &mut ChatState,
    language: UiLanguage,
    enabled: bool,
) {
    let tr = |ja, en| language.text(ja, en);
    let default = tr("システム既定の出力", "System default output");
    let selection = selected.as_deref().map_or_else(
        || default.to_owned(),
        |id| output_refresh::saved_output(&state.tts_output_devices, id)
            .map_or_else(
                || tr("保存済みの出力（未接続・未確認）", "Saved output (disconnected or unchecked)").to_owned(),
                |device| bounded_profile_label(&device.label, 50),
            ),
    );
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(tr("BGMの出力", "BGM output"));
            if ui.add_enabled(state.tts_output_devices_pending.is_none(),
                egui::Button::new(tr("出力一覧を確認", "List output devices")))
                .clicked()
            {
                state.tts_output_devices_error = None;
                state.studio.output_inventory_automatic = false;
                state.studio.output_refresh.mark_started(Instant::now());
                state.tts_output_devices_pending = Some(Mutex::new(start_tts_output_device_enumeration()));
            }
            egui::ComboBox::from_id_salt("bgm-output-device")
                .selected_text(selection)
                .show_ui(ui, |ui| {
                    ui.selectable_value(selected, None, default);
                    for device in &state.tts_output_devices {
                        ui.selectable_value(selected, Some(device.id.clone()), &device.label);
                    }
                });
        });
    });
    ui.small(tr(
        "発話とは独立した出力です。特定機器を選んだときは、その機器が使えない場合に別の出力へ切り替えません。",
        "BGM and speech use independent output settings. A selected device never falls back to another output.",
    ));
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BatterySupportCounts { reported: u32, unreported: u32, unverified: u32 }

#[cfg(target_os = "macos")]
impl BatterySupportCounts {
    fn record(&mut self, status: audio_output::BatteryStatus) {
        use audio_output::BatteryStatus::*;
        let slot=match status {
            Reported {..} => &mut self.reported,
            Unavailable => &mut self.unreported,
            Pending | Expired => &mut self.unverified,
        };
        *slot=slot.saturating_add(1);
    }
    fn label(self, language: UiLanguage) -> String {
        let tr=|ja,en| language.text(ja,en);
        format!("{}: {} {} / {} {} / {} {}",tr("この起動中のBluetooth残量確認（回数、保存なし）","Bluetooth checks this session (counts, not saved)"),
            tr("報告あり","Reported"),self.reported,tr("報告なし","Unreported"),self.unreported,
            tr("未確認","Unverified"),self.unverified)
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn reconcile_v0030_bluetooth_support_totals_show_three_buckets_without_device_metadata() {
    use audio_output::BatteryStatus::*;
    let mut counts=BatterySupportCounts::default();
    for result in [Reported{percent:0,age:Duration::ZERO}, Unavailable, Pending, Expired] {
        counts.record(result);
    }
    assert_eq!((counts.reported,counts.unreported,counts.unverified),(1,1,2));
    assert_eq!(counts.label(UiLanguage::English),
        "Bluetooth checks this session (counts, not saved): Reported 1 / Unreported 1 / Unverified 2");
    assert_eq!(BatterySupportCounts::default().reported,0);
}

#[cfg(target_os = "macos")]
struct OutputPreview {
    policy: super::SpeechOutputPolicy,
    observed_at: SystemTime,
    battery: Option<audio_output::BatteryObservation>,
    route: Result<(audio_output::RouteSource, Option<String>), audio_output::OutputPreviewFailure>,
}

#[cfg(target_os = "macos")]
pub(crate) fn speech_route_summary(
    source: audio_output::RouteSource,
    label: Option<&str>,
    language: UiLanguage,
) -> String {
    use audio_output::{FallbackReason, RouteSource};

    let tr = |ja, en| language.text(ja, en);
    let name = label
        .filter(|value| value.chars().any(|c| !c.is_control() && !c.is_whitespace()))
        .map(|value| bounded_profile_label(value, 60))
        .unwrap_or_else(|| tr("機器名は不明", "Device name unavailable").to_owned());
    match source {
        RouteSource::Fixed => format!("{} · {name}", tr("固定先", "Fixed device")),
        RouteSource::SystemDefault => format!("{} · {name}", tr("自動：システム既定", "Automatic: system default")),
        RouteSource::AutomaticFallback(reason) => {
            let reason = match reason {
                FallbackReason::BluetoothBatteryEmpty => tr("既定のBluetooth機器が残量0%を報告", "Default Bluetooth device reported 0%"),
                FallbackReason::BluetoothDisconnected => tr("既定のBluetooth機器が切断", "Default Bluetooth device disconnected"),
                FallbackReason::DefaultUnavailable => tr("システム既定の出力を利用できない", "System default output unavailable"),
                FallbackReason::BuiltinExcluded => tr("内蔵出力を自動選択から除外", "Built-in output excluded from automatic selection"),
            };
            format!("{} · {name} · {reason}", tr("自動：代替出力", "Automatic: alternate output"))
        }
    }
}

#[cfg(target_os = "macos")]
fn speech_output_preview_failure(reason: audio_output::OutputPreviewFailure, language: UiLanguage) -> &'static str {
    use audio_output::OutputPreviewFailure::*;

    match reason {
        InvalidFixedId => language.text(
            "固定先の設定を読み取れません。音声設定で機器を選び直してください。",
            "Saved output is invalid. Select the device again in audio settings.",
        ),
        MissingFixedDevice => language.text(
            "固定先が見つかりません。機器を再接続してください。他の出力には切り替えません。",
            "The fixed device is missing. Reconnect it. Speech does not switch outputs.",
        ),
        BatteryEmpty => language.text(
            "固定先のBluetooth機器が残量0%を報告しました。充電後に再接続してください。",
            "The fixed Bluetooth device reported 0%. Charge and reconnect it.",
        ),
        FixedUnavailable => language.text(
            "固定先を利用できるか確認できません。他の出力には切り替えません。",
            "The fixed device could not be verified. Speech does not switch outputs.",
        ),
        AutomaticUnavailable => language.text(
            "自動：利用できる出力を確認できません。",
            "Automatic: no usable output could be verified.",
        ),
    }
}

#[cfg(target_os = "macos")]
fn bluetooth_battery_line(report: audio_output::BatteryObservation, now: Instant, language: UiLanguage) -> String {
    use audio_output::BatteryStatus::*;
    let tr = |ja,en| language.text(ja,en);
    let status = match report.status(now) {
        Pending => tr("確認時間内に応答なし", "No answer within the check window").into(),
        Unavailable => tr("残量報告なし・不明", "No battery reading reported").into(),
        Expired => tr("不明（観測期限切れ）", "Unknown (reading expired)").into(),
        Reported { percent, age } => format!("{percent}% · {} {} s",tr("観測開始から","Check started"),age.as_secs()),
    };
    format!("{}: {status}",tr("Bluetooth残量の確認","Bluetooth battery check"))
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn reconcile_v0018_battery_preview_shows_distinct_pending_missing_and_zero_without_identity() {
    use audio_output::BatteryObservation::*;
    let now=Instant::now();
    let render=|report,time| bluetooth_battery_line(report,time,UiLanguage::English);
    assert!(render(Pending,now).contains("No answer"));
    assert!(render(Unavailable,now).contains("No battery reading"));
    assert!(render(Reported { percent:0,probe_started:now },now).contains("0%"));
    let stale=render(Reported{percent:0,probe_started:now},now+Duration::from_secs(3));
    assert!(stale.contains("expired") && !stale.contains("0%"));
}

#[cfg(target_os = "macos")]
fn speech_output_preview(ui: &mut egui::Ui, settings: &AppSettings, studio: &mut Studio, busy: bool) {
    let tr = |ja, en| settings.ui_language.text(ja, en);
    if let Some(pending) = studio.output_preview_pending.as_mut() {
        match pending.get_mut().map_or(Err(mpsc::TryRecvError::Disconnected), |rx| rx.try_recv()) {
            Ok(report) => {
                if report.policy == super::SpeechOutputPolicy::capture(settings)
                    && let Some(battery) = report.battery {
                    studio.battery_support_counts.record(battery.status(Instant::now()));
                }
                studio.output_preview = Some(report);
                studio.output_preview_pending = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => studio.output_preview_pending = None,
            Err(mpsc::TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(100)),
        }
    }
    let pending = studio.output_preview_pending.is_some();
    if ui.add_enabled(!busy && !pending, egui::Button::new(tr(
        "次の発話の出力を無音で確認",
        "Check next speech output silently",
    ))).clicked() {
        studio.output_preview = None;
        let policy = super::SpeechOutputPolicy::capture(settings);
        let (tx, rx) = mpsc::channel();
        studio.output_preview_pending = Some(Mutex::new(rx));
        // Query device metadata on a worker. No speaker stream, synthesis,
        // application settings, or operating-system routing are touched.
        thread::spawn(move || {
            let (route,battery) = audio_output::observe_speech_output(policy.device.as_deref(), policy.exclude_builtin, &policy.preferred_wired);
            let _ = tx.send(OutputPreview { policy, observed_at: SystemTime::now(), battery, route });
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }

    ui.small(studio.battery_support_counts.label(settings.ui_language));
    if studio.output_preview_pending.is_some() {
        ui.small(tr("出力を無音で確認しています…", "Checking output without playing audio…"));
    } else if let Some(report) = studio.output_preview.as_ref() {
        if report.policy != super::SpeechOutputPolicy::capture(settings) {
            ui.small(tr(
                "出力設定を変更しました。無音確認は前の設定の結果です。再確認してください。",
                "Output settings changed. The silent check was for the previous selection. Check again.",
            ));
            return;
        }
        let age = age(Some(report.observed_at), settings.ui_language);
        let summary = match &report.route {
            Ok((source, label)) => speech_route_summary(*source, label.as_deref(), settings.ui_language),
            Err(reason) => speech_output_preview_failure(*reason, settings.ui_language).to_owned(),
        };
        let fresh = report.observed_at.elapsed().is_ok_and(|elapsed| elapsed < Duration::from_secs(15));
        if fresh {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        let scope = if fresh {
            tr("次の発話の見込み", "Preview for next speech")
        } else {
            tr("前回の無音確認（再確認してください）", "Previous silent check (check again)")
        };
        ui.small(format!("{scope} · {age} · {summary}"));
        if let Some(report) = report.battery {
            ui.small(bluetooth_battery_line(report, Instant::now(), settings.ui_language));
        }
        ui.small(tr(
            "確認時点の見込みです。実際に聞こえるかや、発話中の切断時の動作は確認していません。",
            "This is a snapshot, not a test of audible output or disconnects during speech.",
        ));
    }
}

#[cfg(target_os = "macos")]
fn wired_fallback_preferences(
    ui: &mut egui::Ui,
    order: &mut Vec<String>,
    choices: &[AudioOutputDeviceChoice],
    enabled: bool,
    language: UiLanguage,
) {
    const MAX_PREFERENCES: usize = 32;
    let tr = |ja, en| language.text(ja, en);
    ui.add_enabled_ui(enabled, |ui| {
        ui.collapsing(tr("同順位の有線出力の優先順", "Wired fallback order"), |ui| {
            ui.small(tr(
                "既定の出力が使えないときだけ、同じ優先度の有線機器をこの順に試します。",
                "Only when system default fails, try equally ranked wired devices in this order.",
            ));
            let mut edit = None;
            for (index, id) in order.iter().enumerate() {
                let name = choices.iter().find(|choice| choice.wired_fallback && &choice.id == id)
                    .map(|choice| bounded_profile_label(&choice.label, 60))
                    .unwrap_or_else(|| tr("保存済み機器（未接続・未確認）", "Saved device (disconnected or unchecked)").to_owned());
                ui.push_id(("wired-order", index), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{}. {name}", index + 1));
                        if ui.add_enabled(index > 0, egui::Button::new(tr("上へ", "Up"))).clicked() {
                            edit = Some((index, Some(index - 1)));
                        }
                        if ui.add_enabled(index + 1 < order.len(), egui::Button::new(tr("下へ", "Down"))).clicked() {
                            edit = Some((index, Some(index + 1)));
                        }
                        if ui.button(tr("削除", "Remove")).clicked() {
                            edit = Some((index, None));
                        }
                    });
                });
            }
            match edit {
                Some((index, Some(other))) => order.swap(index, other),
                Some((index, None)) => { order.remove(index); }
                None => {}
            }
            if order.len() < MAX_PREFERENCES {
                egui::ComboBox::from_id_salt("wired-fallback-add")
                    .selected_text(tr("有線機器を優先順に追加", "Add a wired device"))
                    .show_ui(ui, |ui| {
                        let mut any = false;
                        for choice in choices.iter().filter(|choice| choice.wired_fallback) {
                            if order.contains(&choice.id) {
                                continue;
                            }
                            any = true;
                            if ui.selectable_label(false, bounded_profile_label(&choice.label, 60)).clicked() {
                                order.push(choice.id.clone());
                            }
                        }
                        if !any {
                            ui.small(tr("追加できる機器がなければ、出力一覧を更新してください。", "Refresh the output list if there is no device to add."));
                        }
                    });
            }
            ui.small(tr("「音声設定を保存」で次回も使えます。", "Use Save audio settings to keep this order."));
        });
    });
}

fn format_speech_output_receipt(
    receipt: &super::SpeechOutputLabel,
    speech_active: bool,
    next: &super::SpeechOutputPolicy,
    language: UiLanguage,
) -> String {
    let tr = |ja, en| language.text(ja, en);
    #[cfg(target_os = "macos")]
    let label = speech_route_summary(receipt.route, receipt.name.as_deref(), language);
    #[cfg(not(target_os = "macos"))]
    let label = receipt.name.as_deref().unwrap_or_else(|| tr("機器名は不明", "Device name unavailable"));

    let scope = match (speech_active, &receipt.policy == next) {
        (true, _) => tr("今回の発話に固定した出力先", "Output pinned for this utterance"),
        (false, true) => tr("前回の発話で選んだ出力先", "Output chosen for the last utterance"),
        (false, false) => tr("前回の発話で選んだ出力先（変更前の設定）", "Output chosen for the last utterance (previous setting)"),
    };
    let freshness = age(Some(receipt.selected_at), language);
    format!("{scope} · {label} · {freshness}")
}

#[cfg(target_os = "macos")]
fn realtime_status_line(state: &ChatState, language: UiLanguage) -> Option<String> {
    use audio_output::RealtimeSink;
    if state.speech_pending.is_none() || state.speech_route != Some(TtsRoute::OpenAiRealtime) {
        return None;
    }
    let tr = |ja, en| language.text(ja, en);
    let sink = state.speech_pinned_output.as_ref()
        .and_then(|receipt| receipt.try_lock().ok())
        .and_then(|receipt| receipt.as_ref().and_then(|label| label.realtime_sink));
    let phase = if state.speech_cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
        tr("出力を停止中", "Stopping output")
    } else if state.speech_playback_announced {
        tr("アプリ側で出力を検出", "App detected output")
    } else if sink == Some(RealtimeSink::BluetoothBuffered) {
        tr("全音声の受信完了待ち（Bluetooth）", "Waiting for all audio (Bluetooth)")
    } else {
        tr("出力準備・音声受信待ち", "Preparing output / waiting for audio")
    };
    let input_hz = crate::openai_realtime_tts::OUTPUT_SAMPLE_RATE;
    let input = tr("PCM入力", "PCM input");
    let output = match sink {
        Some(RealtimeSink::Streaming { configured_rate_hz }) => {
            format!("{} {configured_rate_hz} Hz", tr("設定された出力", "Configured output"))
        }
        _ => tr("出力レート未確認", "Output rate unverified").to_owned(),
    };
    Some(format!("{phase} · {input} {input_hz} Hz · {output}"))
}

fn can_edit_device_selection(
    input: bool,
    busy: bool,
    speech_active: bool,
    chat_pending: bool,
    preset_pending: bool,
) -> bool {
    !busy || (!input && speech_active && !chat_pending && !preset_pending)
}

fn input_device_picker(ui: &mut egui::Ui, selected: &mut Option<String>, devices: &[MicrophoneDeviceChoice],
    label: String, language: UiLanguage) -> egui::Response {
    let salt = ("studio-device", true);
    let id = ui.make_persistent_id(salt);
    let escape = egui::ComboBox::is_open(ui.ctx(), id)
        && ui.input(|input| input.key_pressed(egui::Key::Escape));
    let mut candidate = selected.clone();
    let pick = egui::ComboBox::from_id_salt(salt)
        .width(ui.available_width().clamp(96.0, 370.0))
        .selected_text(label)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut candidate, None, language.text("システム既定の入力", "Default input"));
            for device in devices {
                ui.selectable_value(&mut candidate, Some(device.id.clone()), &device.label);
            }
        });
    // Let egui close just this open list. A simultaneous row action cannot
    // change the preference on the dismissal frame.
    if !escape { *selected = candidate; }
    pick.response
}

#[test]
fn v0938_escape_closes_open_input_list_and_preserves_selection_and_draft() {
    let ctx = egui::Context::default();
    let mut selected = Some("fixture-input".to_owned());
    let mut editor = "fixture draft".to_owned();
    let mut combo_id = None;
    let salt = ("studio-device", true);
    for step in 0..3 {
        let mut input = egui::RawInput::default();
        if step == 2 {
            input.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        }
        let _ = ctx.run_ui(input, |ui| {
            let id = ui.make_persistent_id(salt);
            if step == 0 { egui::Popup::open_id(ui.ctx(), id.with("popup")); }
            if step == 1 { assert!(egui::ComboBox::is_open(ui.ctx(), id)); }
            let pick = input_device_picker(ui, &mut selected, &[], "Fixture input".into(), UiLanguage::English);
            combo_id = Some(pick.id);
            ui.text_edit_singleline(&mut editor);
        });
    }
    assert_eq!(selected.as_deref(), Some("fixture-input"));
    assert_eq!(editor, "fixture draft");
    assert!(!egui::ComboBox::is_open(&ctx, combo_id.unwrap()));
}

fn saved_input_notice(age:Option<Duration>,listed:bool,truncated:bool,language:UiLanguage)->&'static str {
    use crate::stt_failure::{SavedInputStatus,saved_input_status};
    let tr=|ja,en|language.text(ja,en);
    let input_status=saved_input_status(age.map(|elapsed|elapsed.as_secs()),listed,truncated);
    match input_status {
            SavedInputStatus::NotListedYet => tr("保存した入力は未確認です。上の一覧ボタンで確認できます（録音なし）。", "Saved input not checked. List input devices above without recording."),
            SavedInputStatus::MissingAtLastList => tr("前回の一覧に保存した入力がありません。再接続・再取得してから手動で試してください。既定入力には切り替えません。", "Saved input was missing from the last list. Reconnect and refresh it before trying manually. The default input is not substituted."),
            SavedInputStatus::ListWasTruncated => tr("前回の一覧が上限に達したため、保存した入力の有無は断定できません。", "The last list reached its limit; missing from that list does not prove disconnection."),
            SavedInputStatus::ListedNotTested => tr("前回の一覧にありました。入力信号・権限・現在の接続は未確認です。", "Listed last time. Input signal, permission and current connection are unverified."),
            SavedInputStatus::StaleList => tr("前回の入力一覧は古く、現在の接続は未確認です。上の一覧ボタンで確認してください。", "The last input list is stale; current connection is unverified. List input devices again."),
    }
}

#[test]
fn reconcile_v0122_age_and_historical_inventory_never_claim_current_microphone_connection() {
    let recent=Some(Duration::from_secs(59));
    let old=Some(Duration::from_secs(90));
    let language=UiLanguage::English;
    assert_eq!(age_elapsed(old,language),"1 min ago");
    assert!(saved_input_notice(recent,true,false,language).contains("current connection are unverified"));
    assert!(saved_input_notice(old,true,false,language).contains("list is stale"));
    assert!(saved_input_notice(recent,false,false,language).contains("not substituted"));
    assert!(saved_input_notice(recent,false,true,language).contains("does not prove disconnection"));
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
    let now = Instant::now();
    let input_age = state.studio.input_inventory_at.and_then(|at| now.checked_duration_since(at));
    if input && input_age.is_some() { ui.ctx().request_repaint_after(Duration::from_secs(1)); }
    let checked = if input { state.studio.input_inventory_at.is_some() } else { state.studio.output_inventory_at.is_some() };
    let list_age = if input { age_elapsed(input_age, language) } else { age(state.studio.output_inventory_at, language) };
    let name = if input {tr("マイク入力", "Microphone input")} else {tr("次の発話の出力設定", "Output setting for next speech")};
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
            state.status = match language {
                UiLanguage::Japanese => format!("{name}の一覧を確認しています…"),
                UiLanguage::English => format!("Checking {name}…"),
            };
        }
        if pending {
            ui.small(tr("取得中…", "Checking…"));
        }
        if !pending || (input && checked) {
            ui.small(format!("{} {list_age}", tr("一覧取得", "Last checked:")));
        }
    });
    let speech_active = state.speech_pending.is_some();
    // The speech worker already has a snapshot. Only output preferences
    // can change here during speech, not microphone or preset controls.
    let can_edit = can_edit_device_selection(
        input, busy, speech_active, state.pending.is_some(), pending_preset,
    );
    ui.add_enabled_ui(can_edit && (!pending || (!input && state.studio.output_inventory_automatic)), |ui| {
        if input {
            input_device_picker(ui, &mut settings.microphone_device_id, &state.microphone_devices, label, language);
        } else {
            egui::ComboBox::from_id_salt(("studio-device", false))
                .width(ui.available_width().clamp(96.0, 370.0))
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut settings.tts_output_device_id, None, automatic_speech_output_label(language));
                    for device in &state.tts_output_devices {
                        ui.selectable_value(&mut settings.tts_output_device_id, Some(device.id.clone()), &device.label);
                    }
                });
        }
    });
    if !input
        && let Some(output) = &state.speech_pinned_output
        && let Ok(label) = output.try_lock()
        && let Some(label) = label.as_ref()
    {
        ui.small(format_speech_output_receipt(
            label,
            speech_active,
            &super::SpeechOutputPolicy::capture(settings),
            language,
        ));
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    if !input {
        if speech_active {
            ui.small(tr(
                "変更・保存は次の発話から適用します。準備中・再生中の発話の出力先は変わりません。",
                "Edits and saves apply from the next utterance. Preparing or playing speech keeps its output.",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(status) = realtime_status_line(state, language) {
                ui.small(status);
            }
            if settings.tts_output_device_id.is_none() {
                ui.add_enabled(can_edit, egui::Checkbox::new(
                    &mut settings.tts_auto_exclude_builtin,
                    tr("自動選択から内蔵スピーカーを除外", "Exclude built-in speakers in automatic mode"),
                ));
                wired_fallback_preferences(
                    ui,
                    &mut settings.tts_auto_wired_preference,
                    &state.tts_output_devices,
                    can_edit,
                    language,
                );
            }
            speech_output_preview(ui, settings, &mut state.studio, busy);
            ui.collapsing(tr("出力判定の診断（このアプリ内のみ）", "Output routing diagnostics (this app only)"), |ui| {
                if let Some((speech, preview)) = audio_output::local_output_resolution_counts() {
                    ui.small(format!(
                        "{}: {}/{} · {}: {}/{}",
                        tr("発話", "Speech"), speech.over_120_ms, speech.attempts,
                        tr("無音確認", "Silent checks"), preview.over_120_ms, preview.attempts,
                    ));
                    ui.small(tr(
                        "120ms超／判定回数。機器名・ID・発話は記録せず、保存や送信もしません。",
                        "Over 120 ms / decisions. Device labels, IDs and speech are not recorded. Nothing is saved or sent.",
                    ));
                }
                if let Some(wait) = crate::openai_realtime_tts::local_waits() {
                    ui.small(format!("{}: {}ms / {}ms",tr("Realtime 累積: サーバー受信待ち／出力キュー詰まり","Realtime cumulative: server wait / output queue backpressure"),wait.receive_ms,wait.backpressure_ms));
                }
                if let Some(rows) = audio_output::local_preflight_stages() {
                    ui.small(tr("機器種別ごとの接続確認／構成取得（平均ms・回数）", "By device type: connection / configuration (mean ms, count)"));
                    let average = |stage: audio_output::StageTotal| stage.total_ms.checked_div(u128::from(stage.count))
                        .map(|ms| format!("{ms}ms ({})",stage.count)).unwrap_or_else(|| "—".into());
                    for (label,row) in [tr("内蔵","Built-in"),tr("有線","Wired"),"Bluetooth",tr("その他","Other")].into_iter().zip(rows) {
                        ui.small(format!("{label}: {} / {}",average(row.connection),average(row.config)));
                    }
                }
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            });
        }
        if settings.tts_output_device_id.is_some() {
            ui.small(tr(
                "固定モード：選んだ機器だけに出力します。使えない場合は別の機器へ切り替えません。",
                "Fixed mode: uses only the selected device. If it is unavailable, speech does not switch outputs.",
            ));
        } else if settings.tts_auto_exclude_builtin {
            ui.small(tr(
                "自動モード：システム既定でも内蔵出力は使いません。利用できる出力がなければ発話しません。",
                "Automatic mode: never uses the built-in output, even when it is the system default. Speech does not start if no eligible output is available.",
            ));
        } else {
            ui.small(tr(
                "自動モード：発話ごとに利用可能なシステム既定を使います。使えない場合（Bluetoothの切断・残量0%など）は内蔵スピーカーを優先し、利用可能な別のスピーカーを選びます。",
                "Automatic mode: uses the available system default for each new utterance. If unavailable (for example, Bluetooth disconnected or reported at 0%), it looks for another available speaker, preferring the built-in output.",
            ));
        }
        if settings.tts_output_device_id.is_none() {
            ui.small(tr(
                "AirPlay・HDMI・仮想出力は自動の代替にしません。システム既定に指定して利用可能なときは使えます。",
                "AirPlay, HDMI, and virtual outputs are never automatic fallbacks. They can be used if explicitly set as the available system default.",
            ));
        }
        ui.small(tr(
            "発話の途中では機器を切り替えたり、同じ台詞を再生し直したりしません。",
            "An utterance never moves to another device or replays automatically after it starts.",
        ));
    }
    if input && !pending && state.microphone_devices_error.is_none()
        && let Some(selected) = settings.microphone_device_id.as_deref()
    {
        let selected_listed = state.microphone_devices.iter().any(|device| device.id == selected);
        ui.small(saved_input_notice(input_age, selected_listed, state.microphone_devices_truncated, language));
    }
    let error = if input {&state.microphone_devices_error} else {&state.tts_output_devices_error};
    if let Some(message) = error {
        ui.colored_label(egui::Color32::LIGHT_RED, format!("一覧取得失敗　{message}"));
    } else if input && state.microphone_devices_truncated {
        ui.small("入力候補の上限64件に達しました。一覧にない機器があります。");
    } else if input && !checked {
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
    let language = settings.ui_language;
    let tr = |ja, en| language.text(ja, en);
    ui.strong(format!("{}: {}", tr("次の発話", "Next speech"), voice_label(settings)));
    if let Some(profile) = settings.persona_profiles.iter().find(|item| item.id == settings.active_persona_profile_id) {
        let registered = profile.tts.as_ref().map_or_else(|| "未登録".into(), |tts| {
            format!("{} · {}", tts.backend.label(), tts.persona_voice_label())
        });
        ui.small(format!("{}: {registered}", tr("プロフィール登録", "Profile voice")));
    }
    ui.small(probe_label(settings, state));
    if let Some(active) = state.speech_route {
        let phase = if state.speech_playback_announced {
            tr("アプリから出力中", "Output observed by the app")
        } else {
            tr("準備・合成／出力待ち", "Preparing / synthesizing; no output yet")
        };
        ui.label(format!("{phase} · {}", active.label()));
    }
    let current = VoiceTarget::capture(settings);
    if let Some(receipt) = state.studio.last {
        let scope = if receipt.target == current {
            tr("選択中の経路", "current route")
        } else {
            tr("以前の経路", "previous route")
        };
        ui.small(format!("{} · {} · {scope} · {} · {}",
            tr("直近の処理", "Last result"),
            receipt.target.route.label(), tr(receipt.outcome.0, receipt.outcome.1),
            age(Some(receipt.at), language)));
        if !matches!(receipt.category, "completed" | "cancelled" | "cancelled_observed" | "sent_ack_unknown" | "send_unconfirmed") {
            let success = if state.studio.last_success == Some(current) {
                age(state.studio.success_at, language)
            } else {
                tr("記録なし", "No record").into()
            };
            ui.small(format!("{} {success}. {}",
                tr("選択中の経路の直近の処理完了", "Last completion for current route:"),
                tr("音声設定と機器一覧を確認してから、手動で再テストしてください。",
                   "Check your voice settings and device list, then run a manual test.")));
        }
    }
    ui.small(tr("接続確認は機器や話者を含みません。処理完了後に耳で音を確認してください。", "Connection checks do not verify devices or speakers. Listen after playback to confirm audio."));
}

fn shareable_build_id(value: &str) -> &str {
    // A human-supplied build tag may contain a private identifier. The
    // clipboard summary only exposes a commit-like or timestamp-like ID.
    if (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        value
    } else {
        "unverified"
    }
}

pub(super) fn shareable_summary(state: &ChatState, provider: LlmProvider) -> String {
    // Avoid serializing the settings, status strings, provider text or paths.
    let (route, last) = state.studio.last.map_or(("none", "unverified"), |entry| (entry.target.route.telemetry_id(), entry.category));
    let provider = match provider {
        LlmProvider::Ollama => "ollama",
        LlmProvider::OpenAiCompatible => "openai_compatible",
        LlmProvider::MlxLmServer => "mlx_lm_compatible",
        LlmProvider::Candle => "candle_local",
    };
    format!(
        "vomora {}  build={}  syphon={}  llm_method={}  last_tts={}  result={}  last_stt_error={}",
        env!("CARGO_PKG_VERSION"), shareable_build_id(build_label()), cfg!(all(target_os="macos", feature="syphon")),
        provider, route, last, state.studio.last_stt_failure.unwrap_or("none"),
    )
}

pub(super) fn finish_share_review(review: &mut Option<String>, confirmed: bool) -> Option<String> {
    review.take().filter(|_| confirmed)
}

fn show_notice_transition(studio: &mut Studio, notice: &ShowApplyNotice, now: Instant) -> bool {
    if studio.show_a11y_notice.as_ref().is_some_and(|(name, outcome, at)|
        name == &notice.name && *outcome == notice.outcome
            && now.saturating_duration_since(*at) < Duration::from_secs(6))
    { return false; }
    studio.show_a11y_notice = Some((notice.name.clone(), notice.outcome, now));
    true
}

pub(super) fn show_outcome_a11y(ui: &mut egui::Ui, studio: &mut Studio, notice: Option<&ShowApplyNotice>, now: Instant, language: UiLanguage) {
    let Some(notice) = notice else { return };
    let Some(description) = notice.describe(now, language) else { return };
    let response = ui.push_id("show-outcome-live", |ui| ui.small(description)).inner;
    if ui.ctx().accesskit_node_builder(response.id, |_| ()).is_some()
        && show_notice_transition(studio, notice, now)
    {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_live(egui::accesskit::Live::Polite);
            node.set_live_atomic();
        });
    }
    ui.ctx().request_repaint_after(notice.expires_at.saturating_duration_since(now));
}

#[test]
fn v0936_same_show_status_announces_once_then_changed_status_announces_again() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut studio = Studio::default();
    let now = Instant::now();
    let mut announced = 0;
    for seconds in 0..=6 {
        let notice = ShowApplyNotice {
            name: "Fixture".into(),
            outcome: if seconds < 5 { ShowApplyOutcome::Applied } else { ShowApplyOutcome::Failed },
            expires_at: now + Duration::from_secs(10),
        };
        let mut ui_output = ctx.run_ui(egui::RawInput::default(), |ui|
            show_outcome_a11y(ui, &mut studio, Some(&notice), now + Duration::from_secs(seconds), UiLanguage::English));
        let frame = ui_output.platform_output.accesskit_update.take().unwrap();
        let additions = frame.nodes.into_iter().filter(|(_, n)| n.live() == Some(egui::accesskit::Live::Polite)).count();
        assert_eq!(additions, usize::from(seconds == 0 || seconds == 5));
        announced += additions;
    }
    assert_eq!(announced, 2);
}

struct KeyboardShowSelection { draft: Option<String> }

#[derive(Clone, Copy)]
enum ShowSelectionAction { Previous, Next, Confirm, Dismiss }

fn edit_keyboard_show(
    selection: &mut Option<KeyboardShowSelection>, ids: &[&str], action: ShowSelectionAction,
    enabled: bool,
) -> Option<String> {
    let current = selection.as_mut()?;
    let focused = current.draft.as_deref().and_then(|id| ids.iter().position(|candidate| *candidate == id));
    match action {
        ShowSelectionAction::Previous | ShowSelectionAction::Next => {
            let next = match (focused, action) {
                (Some(index), ShowSelectionAction::Previous) => index.saturating_sub(1),
                (Some(index), _) => index.saturating_add(1).min(ids.len().saturating_sub(1)),
                (None, _) => 0,
            };
            current.draft = ids.get(next).map(|value| value.to_string());
        }
        ShowSelectionAction::Confirm if enabled && focused.is_some() => {
            return selection.take().and_then(|edit| edit.draft);
        }
        ShowSelectionAction::Dismiss => { selection.take(); }
        ShowSelectionAction::Confirm => {}
    }
    None
}

fn keyboard_show_status(candidate: Option<&str>, language: UiLanguage) -> String {
    if let Some(name) = candidate {
        format!("{}: {}", language.text("候補（未適用）", "Candidate (not applied)"), persona_display_name(name))
    } else {
        language.text("未選択。上下キーで候補を選びます。", "No selection. Use Up or Down to choose a candidate.").to_owned()
    }
}

fn show_picker_close_button(ui: &mut egui::Ui, language: UiLanguage) -> egui::Response {
    let name = language.text("配信セットの候補一覧を閉じる", "Close show preset choices");
    let response = ui.small_button("×").on_hover_text(name);
    ui.ctx().accesskit_node_builder(response.id, |node| node.set_label(name));
    response
}

pub(super) fn keyboard_show_picker(ui: &mut egui::Ui, studio: &mut Studio, presets: &[ShowPreset],
    visible: &[usize], can_apply: bool, language: UiLanguage) -> Option<ShowPreset> {
    let tr = |ja, en| language.text(ja, en);
    let ids: Vec<_> = visible.iter().filter_map(|&index| presets.get(index))
        .filter(|item| presets.iter().filter(|preset| preset.id == item.id).count() == 1)
        .map(|preset| preset.id.as_str()).collect();
    let opening = studio.keyboard_show_selection.is_none();
    if opening {
        if ui.add_enabled(!ids.is_empty(), egui::Button::new(tr("キーで配信セット候補を選ぶ", "Choose show preset with keyboard"))).clicked() {
            studio.keyboard_show_selection = Some(KeyboardShowSelection { draft: ids.first().map(|id| id.to_string()) });
        } else { return None; }
    } else if ids.is_empty() {
        studio.keyboard_show_selection = None;
        return None;
    }
    let name = studio.keyboard_show_selection.as_ref().and_then(|selection| selection.draft.as_deref())
        .filter(|id| ids.contains(id)).and_then(|id| presets.iter().find(|item| item.id == id)).map(|preset| preset.name.as_str());
    let mut chosen = None;
    ui.group(|ui| {
        let select = ui.push_id("keyboard-show-candidate", |ui| ui.add(egui::Button::new(
            keyboard_show_status(name, language)).wrap())).inner;
        if opening { select.request_focus(); }
        ui.memory_mut(|memory| memory.set_focus_lock_filter(select.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
        let apply = ui.push_id("keyboard-show-apply", |ui| ui.add_enabled(can_apply && name.is_some(),
            egui::Button::new(tr("この候補を適用", "Apply this candidate")))).inner;
        let close = show_picker_close_button(ui, language);
        let scoped = select.has_focus() || apply.has_focus() || close.has_focus()
            || select.lost_focus() || apply.lost_focus() || close.lost_focus();
        let key_action = ui.input_mut(|input| {
            if scoped && input.consume_key(egui::Modifiers::NONE, egui::Key::Escape) { Some(ShowSelectionAction::Dismiss) }
            else if select.has_focus() && input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) { Some(ShowSelectionAction::Previous) }
            else if select.has_focus() && input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) { Some(ShowSelectionAction::Next) }
            else { None }
        });
        let action = key_action.or_else(|| if close.clicked() { Some(ShowSelectionAction::Dismiss) }
            else if single_button_activation(&apply) { Some(ShowSelectionAction::Confirm) } else { None });
        if let Some(action) = action { chosen = edit_keyboard_show(&mut studio.keyboard_show_selection, &ids, action, can_apply); }
    });
    chosen.and_then(|id| presets.iter().find(|preset| preset.id == id).cloned())
}

#[test]
fn v0935_show_candidate_status_does_not_rely_on_color() {
    assert_eq!(keyboard_show_status(Some("Fixture"), UiLanguage::English), "Candidate (not applied): Fixture");
    assert!(keyboard_show_status(None, UiLanguage::Japanese).starts_with("未選択"));
    assert_ne!(ShowApplyOutcome::Applied.label(UiLanguage::English), ShowApplyOutcome::Failed.label(UiLanguage::English));
}

#[test]
fn v0937_three_navigation_edges_never_apply_and_confirm_consumes_candidate_once() {
    let ids = ["a", "b", "c", "d"];
    let mut selection = Some(KeyboardShowSelection { draft: Some("a".into()) });
    for _ in 0..3 { assert_eq!(edit_keyboard_show(&mut selection, &ids, ShowSelectionAction::Next, true), None); }
    assert_eq!(edit_keyboard_show(&mut selection, &ids, ShowSelectionAction::Confirm, false), None);
    assert_eq!(edit_keyboard_show(&mut selection, &ids, ShowSelectionAction::Confirm, true).as_deref(), Some("d"));
    assert_eq!(edit_keyboard_show(&mut selection, &ids, ShowSelectionAction::Confirm, true), None);
}

#[test]
fn v0939_icon_only_close_has_accessible_action_name() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = ctx.run_ui(egui::RawInput::default(), |ui| { show_picker_close_button(ui, UiLanguage::English); });
    let tree = output.platform_output.accesskit_update.unwrap();
    assert!(tree.nodes.iter().any(|(_, node)| node.label() == Some("Close show preset choices")));
}

pub(super) fn resume_notice(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage) {
    if studio.resume_notice {
        ui.group(|ui| {
            ui.label(language.text(
                "画面更新の中断を検出しました。入出力・カメラの機器一覧、モデル/音声の接続、OBSの新しい映像を再確認してください。確認だけでは録音・発話・再接続を開始しません。",
                "The app stopped updating for a while. Recheck your audio and camera devices, model and voice connections, and fresh video in OBS. Checking does not start recording, speech, or reconnection.",
            ));
            if ui.button(language.text("案内を閉じる", "Dismiss")).clicked() {
                studio.resume_notice = false;
            }
        });
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GuideStep { #[default] Avatar, Chat, Voice }

impl GuideStep {
    const ALL: [Self; 3] = [Self::Avatar, Self::Chat, Self::Voice];

    fn label(self, language: UiLanguage) -> &'static str {
        use guide_i18n::UiTextId::*;
        guide_i18n::label(match self { Self::Avatar => AvatarStep, Self::Chat => ChatStep, Self::Voice => VoiceStep }, language)
    }

    fn page(self) -> Page {
        match self { Self::Avatar => Page::Basic, Self::Chat => Page::Advanced, Self::Voice => Page::Audio }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GuideAvatarEvidence { Unselected, Selected, Loading, Replacing, Failed, PreviousKept, Ready }

impl GuideAvatarEvidence {
    pub(super) fn observed(visible: bool, pending: bool, failed: bool) -> Self {
        match (visible, pending, failed) {
            (true, true, _) => Self::Replacing,
            (false, true, _) => Self::Loading,
            (true, false, true) => Self::PreviousKept,
            (false, false, true) => Self::Failed,
            (true, false, false) => Self::Ready,
            (false, false, false) => Self::Unselected,
        }
    }

    pub(super) fn with_review(self, reviewed: bool) -> Self {
        if reviewed && !matches!(self, Self::Loading | Self::Replacing) { Self::Selected } else { self }
    }

    fn label(self, language: UiLanguage) -> &'static str {
        let tr = |ja, en| language.text(ja, en);
        match self {
            Self::Unselected => tr("アバター未確認", "No avatar load observed"),
            Self::Selected => tr("候補の形式を確認済み。まだ読み込んでいません。", "Candidate preflight passed. It is not loaded yet."),
            Self::Loading => tr("読み込み中。表示の準備は未完了です。", "Loading, not ready to show yet."),
            Self::Replacing => tr("切替先を読み込み中。前のアバターを維持しています。", "Loading the replacement; the previous avatar is retained."),
            Self::Failed => tr("読み込み失敗。新しいアバターは表示されていません。", "Load failed; the new avatar is not shown."),
            Self::PreviousKept => tr("切替先の読み込み失敗。前のアバターを維持しています。", "Replacement failed; the previous avatar is retained."),
            Self::Ready => tr("VRMの読み込みとアプリ内の表示準備を確認。", "VRM load and in-app scene readiness observed."),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum GuideRoute { #[default] All, AvatarOnly, Chat, Voice }

impl GuideRoute {
    fn required(self, step: GuideStep) -> bool {
        match self { Self::All => true, Self::AvatarOnly => step == GuideStep::Avatar,
            Self::Chat => step == GuideStep::Chat, Self::Voice => step == GuideStep::Voice }
    }
}

#[derive(Clone, Copy)]
pub(super) enum GuidePreferenceEdit { Bookmark(GuideStep), Reset }

#[derive(Clone, Copy)]
pub(super) struct GuideEvidence { pub avatar: GuideAvatarEvidence, pub chat: bool, pub voice: bool }

impl GuideEvidence {
    fn observed(self, step: GuideStep) -> bool {
        match step { GuideStep::Avatar => self.avatar == GuideAvatarEvidence::Ready, GuideStep::Chat => self.chat, GuideStep::Voice => self.voice }
    }
}

pub(super) fn guide_voice_observed(studio: &Studio, settings: &AppSettings) -> bool {
    studio.last_success == Some(VoiceTarget::capture(settings))
}

fn guide_cursor(studio: &Studio, resume: Option<GuideStep>, proof: GuideEvidence) -> GuideStep {
    studio.guide_cursor.or(resume)
        .or_else(|| GuideStep::ALL.into_iter().find(|step| studio.guide_route.required(*step) && !proof.observed(*step)))
        .or_else(|| GuideStep::ALL.into_iter().find(|step| studio.guide_route.required(*step))).unwrap_or_default()
}

fn visit_guide_step(studio: &mut Studio, step: GuideStep) {
    studio.guide_cursor = Some(step);
    studio.guide_return_step = Some(step);
    studio.page = step.page();
    studio.guide_jump = (step != GuideStep::Voice).then_some(step);
    if step == GuideStep::Voice { studio.jump_to_voice_test = true; }
}

fn return_to_guide_step(studio: &mut Studio) {
    if let Some(step) = studio.guide_return_step.take() {
        studio.guide_cursor = Some(step);
        studio.guide_focus_step = Some(step);
    }
    studio.guide_jump = None;
    studio.jump_to_voice_test = false;
    show_start_guide(studio);
}

pub(super) fn guide_return_shortcut(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage) {
    if studio.guide_return_step.is_some() && ui.button(language.text("ガイドの元の段階へ戻る", "Back to the guide step")).clicked() {
        return_to_guide_step(studio);
        ui.ctx().request_repaint();
    }
}

fn show_start_guide(studio: &mut Studio) {
    studio.guide_hidden = false;
    studio.page = Page::Basic;
}

pub(super) fn reset_guide_view(studio: &mut Studio) {
    studio.guide_cursor = Some(GuideStep::Avatar);
    studio.guide_return_step = None;
    studio.guide_focus_step = None;
    studio.guide_route = GuideRoute::All;
    studio.guide_language = None;
    studio.guide_help_query.clear();
    studio.guide_tour = false;
    studio.guide_jump = None;
    studio.jump_to_voice_test = false;
    show_start_guide(studio);
}

fn close_guide_tour(studio: &mut Studio) {
    studio.guide_tour = false;
    show_start_guide(studio);
}

fn open_guide_tour(studio: &mut Studio) { studio.guide_tour = true; }

fn guide_wrapped_text(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Label::new(text).wrap())
}

fn guide_heading(language: UiLanguage) -> String {
    format!("{APP_DISPLAY_NAME} · {}", language.text("はじめの3ステップ", "First three steps"))
}

#[test]
fn v0915_guide_settings_and_main_window_share_vomora_display_name() {
    assert_eq!(APP_DISPLAY_NAME, "vomora");
    assert!(guide_heading(UiLanguage::English).starts_with(APP_DISPLAY_NAME));
    assert!(guide_heading(UiLanguage::Japanese).starts_with(APP_DISPLAY_NAME));
}

fn guide_step_button(ui: &mut egui::Ui, step: GuideStep, language: UiLanguage, selected: bool) -> egui::Response {
    ui.add(egui::Button::new(step.label(language)).selected(selected).wrap())
}

/// Fixed panel aliases only. No indexing of settings, user names or content.
fn guide_help_target(query: &str) -> Option<GuideStep> {
    let normalized = query.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    match normalized.as_str() {
        "vrm" | "avatar" | "avatar settings" | "アバター" | "アバター設定" => Some(GuideStep::Avatar),
        "local ai" | "local model" | "ローカルai" | "ローカルモデル" => Some(GuideStep::Chat),
        "tts" | "voice test" | "text to speech" | "text-to-speech" | "音声テスト" | "読み上げ" | "音声合成" => Some(GuideStep::Voice),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum GuideTerm { Vrm, LocalAi, Tts, Obs }

impl GuideTerm {
    const ALL: [Self; 4] = [Self::Vrm, Self::LocalAi, Self::Tts, Self::Obs];

    fn label(self) -> &'static str { match self { Self::Vrm => "VRM", Self::LocalAi => "Local AI", Self::Tts => "TTS", Self::Obs => "OBS" } }

    fn explanation(self, language: UiLanguage) -> &'static str {
        let tr = |ja, en| language.text(ja, en);
        match self {
            Self::Vrm => tr("表示する3Dアバターのファイル形式です。", "A file format for the 3D avatar you display."),
            Self::LocalAi => tr("自分の端末で動かす会話モデルです。アバター表示だけなら不要です。", "A chat model running on your own device. It is optional for avatar-only use."),
            Self::Tts => tr("テキストを読み上げる音声合成です。", "Text-to-speech turns written text into audio."),
            Self::Obs => tr("録画・配信に使う別アプリです。初回ガイドには不要です。", "A separate recording and streaming app, not required for this guide."),
        }
    }
}

/// Navigation only; the sole return value is an optional bookmark request.
pub(super) fn local_start_guide(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage,
                               resume: Option<GuideStep>, proof: GuideEvidence) -> Option<GuidePreferenceEdit> {
    if studio.page != Page::Basic || studio.guide_hidden {
        if ui.button(language.text("はじめてのガイドを表示", "Open getting started guide")).clicked() {
            show_start_guide(studio);
            ui.ctx().request_repaint();
        }
        return None;
    }
    let mut bookmark = None;
    ui.group(|ui| {
        let mut guide_lang = studio.guide_language.unwrap_or(language);
        ui.horizontal(|ui| {
            if ui.selectable_value(&mut guide_lang, UiLanguage::Japanese, "日本語").clicked() { studio.guide_language = Some(guide_lang); }
            if ui.selectable_value(&mut guide_lang, UiLanguage::English, "English").clicked() { studio.guide_language = Some(guide_lang); }
        });
        let tr = |ja, en| guide_lang.text(ja, en);
        ui.strong(guide_heading(guide_lang));
        let route_before = studio.guide_route;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut studio.guide_route, GuideRoute::All, tr("全部", "All steps"));
            ui.selectable_value(&mut studio.guide_route, GuideRoute::AvatarOnly, tr("アバターだけ", "Avatar only"));
            ui.selectable_value(&mut studio.guide_route, GuideRoute::Chat, tr("会話", "Chat only"));
            ui.selectable_value(&mut studio.guide_route, GuideRoute::Voice, tr("読み上げ", "Voice only"));
        });
        if studio.guide_route != route_before { studio.guide_cursor = GuideStep::ALL.into_iter().find(|step| studio.guide_route.required(*step)); }
        let cursor = guide_cursor(studio, resume, proof);
        let focus = studio.guide_focus_step.take();
        for step in GuideStep::ALL {
            let evidence = if proof.observed(step) {
                match step {
                    GuideStep::Avatar => proof.avatar.label(guide_lang),
                    GuideStep::Chat => tr("会話の応答あり", "A chat reply was observed"),
                    GuideStep::Voice => tr("アプリで出力を観測（聞こえ方は未確認）", "App observed output; audibility is unverified"),
                }
            } else if step == GuideStep::Avatar { proof.avatar.label(guide_lang) } else { tr("未確認", "Not observed") };
            ui.vertical(|ui| {
                let response = ui.push_id(step.page().key(), |ui| guide_step_button(ui, step, guide_lang, cursor == step)).inner;
                if focus == Some(step) {
                    response.request_focus();
                    response.scroll_to_me(Some(egui::Align::Center));
                }
                if response.clicked() {
                    visit_guide_step(studio, step);
                    ui.ctx().request_repaint();
                }
                ui.small(if studio.guide_route.required(step) { tr("必須", "Required") } else { tr("任意", "Optional") });
                ui.add(egui::Label::new(egui::RichText::new(evidence).small()).wrap());
            });
        }
        ui.collapsing(tr("設定ヘルプを検索", "Search settings help"), |ui| {
            ui.add(egui::TextEdit::singleline(&mut studio.guide_help_query)
                .char_limit(64)
                .hint_text(tr("例：読み上げ、Local AI", "Try voice test or ローカルモデル")));
            if let Some(step) = guide_help_target(&studio.guide_help_query) {
                if ui.push_id("guide-help-result", |ui| guide_step_button(ui, step, guide_lang, false)).inner.clicked() {
                    studio.guide_help_query.clear();
                    visit_guide_step(studio, step);
                    ui.ctx().request_repaint();
                }
            } else if !studio.guide_help_query.trim().is_empty() {
                guide_wrapped_text(ui, tr("一致する設定はありません。", "No matching setting."));
            }
        });
        if ui.button(tr("この段階を次回のしおりにする", "Bookmark this step for next launch")).clicked() {
            bookmark = Some(GuidePreferenceEdit::Bookmark(guide_cursor(studio, resume, proof)));
        }
        if ui.button(tr("ガイドだけ最初から", "Reset guide only")).clicked() { bookmark = Some(GuidePreferenceEdit::Reset); }
        if ui.button(guide_tour_title(guide_lang)).clicked() { open_guide_tour(studio); }
        if ui.button(tr("ガイドを閉じる", "Hide guide")).clicked() { studio.guide_hidden = true; }
        ui.horizontal_wrapped(|ui| {
            for term in GuideTerm::ALL {
                let response = ui.button(term.label());
                egui::Popup::from_toggle_button_response(&response).show(|ui| {
                    ui.set_max_width(260.0);
                    guide_wrapped_text(ui, term.explanation(guide_lang));
                });
            }
        });
        ui.collapsing(tr("オフライン見学（実機テストなし）", "Offline walkthrough (not a device test)"), |ui| {
            ui.small(tr("VRMを読み込まなくてもアバター項目を見学できます。ローカルAIと音声の画面は説明を読むだけにし、送信・試聴・録音は押さなくて構いません。", "You can inspect Avatar settings without loading a model. In Local AI and Voice test, read the controls without sending, previewing audio or recording."));
            ui.small(tr("ネット接続・カメラ・マイク・OBSは不要です。画面を開くだけでは動作確認になりません。", "No network, camera, microphone or OBS is needed. Opening a screen does not verify that it works."));
        });
        if studio.guide_tour {
            let modal = guide_tour_modal(ui.ctx(), guide_lang);
            if modal.inner.clicked() { close_guide_tour(studio); }
        }
    });
    bookmark
}

fn guide_tour_title(language: UiLanguage) -> &'static str {
    language.text("設定見学（操作なし）", "View-only settings tour")
}

fn guide_tour_modal(ctx: &egui::Context, language: UiLanguage) -> egui::ModalResponse<egui::Response> {
    let tr = |ja, en| language.text(ja, en);
    egui::Modal::new(egui::Id::new("welcome-view-only-tour")).show(ctx, |ui| {
        ui.heading(guide_tour_title(language));
        ui.set_max_width(360.0);
        guide_wrapped_text(ui, tr("アバターではVRM、ローカルAIではモデル、音声では出力方式を選びます。ここでは設定の説明だけを表示します。", "Avatar settings choose a VRM, Local AI chooses a model, and Audio chooses an output method. This view only explains the settings."));
        ui.small(tr("音声未設定で見学できます。OBS・カメラ・マイクは初回案内に必須ではありません。", "No voice setup is needed for this tour. OBS, camera and microphone are optional."));
        ui.push_id("back-to-guide", |ui| ui.button(tr("ガイドへ戻る", "Back to guide"))).inner
    })
}

#[test]
fn v0914_open_guide_modal_keeps_focus_across_locale_change() {
    let ctx = egui::Context::default();
    let mut control = None;
    for language in [UiLanguage::Japanese, UiLanguage::English, UiLanguage::Japanese] {
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let response = guide_tour_modal(ui.ctx(), language).inner;
            assert!(response.sense.is_focusable() && !response.clicked());
            if let Some(original) = control {
                assert_eq!(response.id, original);
                assert!(response.has_focus());
            } else {
                control = Some(response.id);
                response.request_focus();
            }
        });
    }
    assert_ne!(guide_tour_title(UiLanguage::Japanese), guide_tour_title(UiLanguage::English));
    assert_eq!(ctx.memory(|m| m.focused()), control);
}

#[test]
fn v0885_v0886_guide_navigation_and_resume_do_not_create_completion() {
    let no_proof = GuideEvidence { avatar: GuideAvatarEvidence::Unselected, chat: false, voice: false };
    let mut studio = Studio::default();
    assert_eq!(guide_cursor(&studio, None, no_proof), GuideStep::Avatar);
    for step in GuideStep::ALL {
        visit_guide_step(&mut studio, step);
        assert_eq!(studio.page, step.page());
        assert!(!no_proof.observed(step));
    }
    assert!(studio.jump_to_voice_test);
    let restored = Studio::default();
    assert_eq!(guide_cursor(&restored, Some(GuideStep::Voice), no_proof), GuideStep::Voice);
    assert!(!no_proof.observed(GuideStep::Voice));
    let avatar_only = GuideEvidence { avatar: GuideAvatarEvidence::Ready, ..no_proof };
    assert_eq!(guide_cursor(&restored, None, avatar_only), GuideStep::Chat);
}

#[test]
fn v0887_v0888_v0889_reopen_guide_and_switch_labels_without_changing_settings() {
    let settings = AppSettings::default();
    let before = serde_json::to_vec(&settings).unwrap();
    let mut studio = Studio { guide_hidden: true, page: Page::Advanced, guide_cursor: Some(GuideStep::Chat), ..default() };
    show_start_guide(&mut studio);
    assert_eq!(studio.page, Page::Basic);
    assert!(!studio.guide_hidden);
    assert_eq!(studio.guide_cursor, Some(GuideStep::Chat));
    for step in GuideStep::ALL {
        assert_ne!(step.label(UiLanguage::English), step.label(UiLanguage::Japanese));
    }
    studio.guide_language = Some(UiLanguage::English);
    assert_eq!(GuideStep::Chat.label(studio.guide_language.unwrap()), "2. Open Local AI settings");
    assert!(studio.last_success.is_none() && !studio.jump_to_voice_test);
    assert_eq!(serde_json::to_vec(&settings).unwrap(), before);
}

#[test]
fn v0890_v0894_avatar_only_never_requires_chat_or_audio() {
    let studio = Studio { guide_route: GuideRoute::AvatarOnly, ..default() };
    let proof = GuideEvidence { avatar: GuideAvatarEvidence::Ready, chat: false, voice: false };
    assert_eq!(guide_cursor(&studio, None, proof), GuideStep::Avatar);
    assert_eq!(GuideStep::ALL.into_iter().filter(|step| studio.guide_route.required(*step)).collect::<Vec<_>>(), [GuideStep::Avatar]);
    assert!(GuideStep::ALL.into_iter().filter(|step| studio.guide_route.required(*step)).all(|step| proof.observed(step)));
}

#[test]
fn v0891_v0893_tour_returns_to_guide_and_reset_does_not_touch_live_state() {
    let mut studio = Studio { guide_cursor: Some(GuideStep::Voice), guide_route: GuideRoute::Voice,
        guide_language: Some(UiLanguage::English), block_audio_starts: true, ..default() };
    open_guide_tour(&mut studio);
    assert!(studio.guide_tour);
    assert!(studio.jump_to_voice_test == false && studio.guide_jump.is_none());
    close_guide_tour(&mut studio);
    assert!(!studio.guide_tour && studio.page == Page::Basic);
    assert_eq!(studio.guide_cursor, Some(GuideStep::Voice));
    reset_guide_view(&mut studio);
    assert_eq!(studio.guide_cursor, Some(GuideStep::Avatar));
    assert_eq!(studio.guide_route, GuideRoute::All);
    assert!(studio.guide_language.is_none() && studio.block_audio_starts);
}

#[test]
fn v0892_avatar_failure_cannot_be_reported_as_ready() {
    use GuideAvatarEvidence::*;
    for (visible, pending, failed, expected) in [
        (false, false, false, Unselected), (false, true, false, Loading),
        (true, true, false, Replacing), (false, false, true, Failed),
        (true, false, true, PreviousKept), (true, false, false, Ready),
    ] {
        let avatar = GuideAvatarEvidence::observed(visible, pending, failed);
        assert_eq!(avatar, expected);
        let proof = GuideEvidence { avatar, chat: false, voice: false };
        assert_eq!(proof.observed(GuideStep::Avatar), expected == Ready);
    }
    assert_ne!(PreviousKept.label(UiLanguage::English), Ready.label(UiLanguage::English));
}

#[test]
fn v0895_v0897_guide_open_find_return_and_hide_source_steps() {
    let mut studio = Studio { page: Page::Advanced, guide_hidden: true, ..default() };
    show_start_guide(&mut studio); // Open: route becomes visible.
    assert!(studio.page == Page::Basic && !studio.guide_hidden);
    visit_guide_step(&mut studio, GuideStep::Voice); // Find: exact destination, no playback.
    assert_eq!(studio.page, Page::Audio);
    assert_eq!(studio.guide_return_step, Some(GuideStep::Voice));
    return_to_guide_step(&mut studio);
    assert_eq!(studio.page, Page::Basic);
    assert_eq!(studio.guide_cursor, Some(GuideStep::Voice));
    assert_eq!(studio.guide_focus_step, Some(GuideStep::Voice));
    assert!(studio.guide_jump.is_none() && !studio.jump_to_voice_test && studio.last_success.is_none());
    studio.guide_hidden = true; // Exit: no reset of current step or session settings.
    assert_eq!(studio.guide_cursor, Some(GuideStep::Voice));
    assert!(studio.guide_hidden);
}

#[test]
fn v0896_glossary_is_bilingual_local_and_nonempty() {
    for term in GuideTerm::ALL {
        assert!(!term.label().is_empty());
        let ja = term.explanation(UiLanguage::Japanese);
        let en = term.explanation(UiLanguage::English);
        assert!(!ja.is_empty() && !en.is_empty() && ja != en);
        assert!(!ja.contains("http") && !en.contains("http"));
    }
}

#[test]
fn v0898_allowed_model_preflight_is_not_render_readiness() {
    use GuideAvatarEvidence::*;
    let empty = GuideAvatarEvidence::observed(false, false, false);
    assert_eq!(empty.with_review(false), Unselected);
    assert_eq!(empty.with_review(true), Selected);
    assert_eq!(GuideAvatarEvidence::observed(false, true, false).with_review(true), Loading);
    assert_eq!(GuideAvatarEvidence::observed(true, false, false).with_review(false), Ready);
    assert_eq!(GuideAvatarEvidence::observed(true, false, false).with_review(true), Selected);
    assert_ne!(Selected.label(UiLanguage::English), Ready.label(UiLanguage::English));
}

#[test]
fn v0899_en_selector_keeps_advanced_tab_and_panel_identity() {
    let mut settings = AppSettings::default();
    let mut studio = Studio::default();
    visit_guide_step(&mut studio, GuideStep::Chat);
    let before = studio.page.key();
    assert_eq!(studio.page.label(UiLanguage::Japanese), "詳細設定");
    let result = settings.change_display_language(UiLanguage::English, |candidate| {
        assert_eq!(candidate.ui_language, UiLanguage::English);
        Ok(())
    });
    assert_eq!(result, Some(Ok(())));
    assert_eq!(studio.page.key(), before);
    assert_eq!(studio.page.label(settings.ui_language), "Advanced");
    assert_eq!(studio.guide_jump, Some(GuideStep::Chat));
}

#[test]
fn v0904_headless_guide_text_wraps_before_final_focusable_control() {
    let ctx = egui::Context::default();
    let prose = "準備ができたアバターを確認してください。".repeat(14);
    let mut control_id = None;
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.allocate_ui_with_layout(egui::vec2(160.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_max_width(160.0);
            let origin = ui.cursor().min.x;
            let text = guide_wrapped_text(ui, &prose);
            let last = ui.push_id("fixture-guide-final-link", |ui| ui.button("Back to guide")).inner;
            assert!(text.rect.right() <= origin + 161.0, "wrapped right: {}", text.rect.right() - origin);
            assert!(text.rect.height() > 28.0);
            assert!(last.rect.top() >= text.rect.bottom() && last.sense.is_focusable());
            control_id = Some(last.id);
            last.request_focus();
        });
    });
    assert_eq!(ctx.memory(|memory| memory.focused()), control_id);
}

#[test]
fn v0905_english_guide_controls_stack_at_narrow_width() {
    let ctx = egui::Context::default();
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.allocate_ui_with_layout(egui::vec2(80.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_max_width(80.0);
            let left = ui.cursor().min.x;
            let mut previous = ui.cursor().min.y;
            for step in GuideStep::ALL {
                let control = guide_step_button(ui, step, UiLanguage::English, false);
                assert!(control.rect.right() <= left + 81.0);
                assert!(control.rect.top() >= previous && control.sense.is_focusable());
                previous = control.rect.bottom();
                let mut studio = Studio::default();
                visit_guide_step(&mut studio, step);
                assert_eq!(studio.page, step.page());
            }
        });
    });
}

#[test]
fn v0906_v0907_headless_mixed_script_and_combining_filename_layout() {
    let name = "声Cafe\u{301}か\u{3099}・VRM.vrm";
    for density in [1.0, 2.0, 3.0] {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(density);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.allocate_ui_with_layout(egui::vec2(135.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_max_width(135.0);
                let start = ui.cursor().min.x;
                let label = crate::localized_vrm_file_label(std::path::Path::new(name), UiLanguage::English);
                assert!(label.ends_with(name));
                let response = guide_wrapped_text(ui, &label);
                assert!(response.rect.right() <= start + 136.0);
                let next = guide_step_button(ui, GuideStep::Voice, UiLanguage::Japanese, false);
                assert!(next.rect.top() >= response.rect.bottom());
                assert!(next.rect.right() <= start + 136.0);
            });
        });
    }
}

#[test]
fn v0909_help_aliases_are_bilingual_exact_and_navigation_only() {
    for (query, expected) in [
        ("  LOCAL   AI ", GuideStep::Chat), ("ローカルモデル", GuideStep::Chat),
        ("Voice Test", GuideStep::Voice), ("音声合成", GuideStep::Voice),
        ("Avatar Settings", GuideStep::Avatar), ("アバター設定", GuideStep::Avatar),
    ] {
        let target = guide_help_target(query).unwrap();
        assert_eq!(target, expected);
        assert_ne!(target.label(UiLanguage::Japanese), target.label(UiLanguage::English));
        let mut studio = Studio::default();
        visit_guide_step(&mut studio, target);
        assert_eq!(studio.page, expected.page());
        assert!(studio.last_success.is_none());
    }
    for unknown in ["", "my profile voice test", "https://example.invalid/tts", "ユキ"] {
        assert_eq!(guide_help_target(unknown), None);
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

#[derive(Clone, Copy)]
struct PaidPreviewApproval {
    scope: u64,
    requested: Instant,
}

fn paid_preview_scope(settings: &AppSettings, sample: tts_test_cache::PreviewLanguage) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    VoiceTarget::capture(settings).fingerprint.hash(&mut hasher);
    TtsRoute::from_settings(settings).hash(&mut hasher);
    settings.openai_tts_instructions.hash(&mut hasher);
    settings.openai_tts_speed.to_bits().hash(&mut hasher);
    settings.openai_realtime_speed.map(f32::to_bits).hash(&mut hasher);
    sample.hash(&mut hasher);
    hasher.finish()
}

impl Studio {
    pub(super) fn clear_voice_preview_approval(&mut self) {
        self.paid_preview_approval = None;
    }
}

fn paid_preview_is_armed(state: &ChatState, settings: &AppSettings, now: Instant) -> bool {
    settings.tts_backend == TtsBackend::OpenAi && state.studio.paid_preview_approval.is_some_and(|approval| {
        now.saturating_duration_since(approval.requested) < Duration::from_secs(20)
            && approval.scope == paid_preview_scope(settings, state.studio.preview_language)
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewAction { AskOrPlay, Confirm, Decline }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewDecision { Armed, Started(usize), Ignored, InvalidReading }

fn apply_preview_action(
    state: &mut ChatState,
    settings: &AppSettings,
    pending_preset: bool,
    stop_requested: bool,
    action: PreviewAction,
    now: Instant,
    launch: impl FnOnce(tts_test_cache::SpeechText, AppSettings, Arc<AtomicU32>, Arc<AtomicU32>, Arc<AtomicU32>) -> SpeechTask,
) -> PreviewDecision {
    if action == PreviewAction::Decline || stop_requested || !can_start_voice_diagnostic_at(state, pending_preset, now) {
        state.studio.paid_preview_approval = None;
        return PreviewDecision::Ignored;
    }
    let paid = settings.tts_backend == TtsBackend::OpenAi;
    if paid && action == PreviewAction::AskOrPlay {
        state.studio.paid_preview_approval = Some(PaidPreviewApproval {
            scope: paid_preview_scope(settings, state.studio.preview_language),
            requested: now,
        });
        return PreviewDecision::Armed;
    }
    let confirmed = paid_preview_is_armed(state, settings, now);
    state.studio.paid_preview_approval = None;
    if (paid && (action != PreviewAction::Confirm || !confirmed)) || (!paid && action != PreviewAction::AskOrPlay)
        || state.studio.last_preview_start.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_millis(250))
    {
        return PreviewDecision::Ignored;
    }
    let Ok(sample) = tts_test_cache::SpeechText::manual_sample(
        if settings.tts_backend == TtsBackend::MacOs { &state.studio.preview_readings } else { "" },
        state.studio.preview_language,
    ) else { return PreviewDecision::InvalidReading };
    let characters = sample.as_str().chars().count();
    state.studio.last_preview_start = Some(now);
    state.status = "音声テストの準備中…".to_owned();
    state.speech_started_at = Some(now);
    state.studio.start_speech(settings);
    state.speech_playback_announced = false;
    state.speech_backend = Some(settings.tts_backend);
    state.speech_route = Some(TtsRoute::from_settings(settings));
    state.speech_text_characters = Some(characters);
    let signals = state.speech_signals_for_new_worker();
    let task = launch(sample, settings.clone(), signals.amplitude, signals.vowel, signals.playback_elapsed_ms);
    state.speech_cancel_requested_at = None;
    state.speech_cancel_reason = None;
    state.speech_stage_marks = Some(task.stages);
    state.speech_pinned_output = Some(task.pinned_output);
    state.speech_cancel = Some(task.cancel);
    state.speech_pending = Some(Mutex::new(task.receiver));
    PreviewDecision::Started(characters)
}

fn preview_route_notice(route: TtsRoute, language: UiLanguage) -> &'static str {
    match route {
        TtsRoute::MacOsSay => language.text("このMacの導入済み音声を使います。試聴文を外部へ送りません。", "Uses an installed Mac voice without sending the sample off-device."),
        TtsRoute::VoicevoxLocal | TtsRoute::MlxAudioLocal | TtsRoute::IrodoriLocal =>
            language.text("試聴文はこのMacのローカル音声サーバーにだけ送ります。", "Sends the sample only to the configured local voice server on this Mac."),
        TtsRoute::OpenAiSpeechApi => language.text("試聴文は確認後にOpenAI Speechへ送られ、料金が発生する場合があります。選択だけでは送信しません。",
            "OpenAI Speech receives the sample only after confirmation and may charge. Selecting this route does not send it."),
        TtsRoute::OpenAiRealtime => language.text("試聴文は確認後にOpenAI Realtimeへ送られ、料金が発生する場合があります。選択だけでは送信しません。",
            "OpenAI Realtime receives the sample only after confirmation and may charge. Selecting this route does not send it."),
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
    use tts_test_cache::PreviewLanguage;
    let now = Instant::now();
    let lang = settings.ui_language;
    ui.small(preview_route_notice(TtsRoute::from_settings(settings), lang));
    let can_test = !stop_requested && can_start_voice_diagnostic_at(state, pending_preset, now);
    ui.horizontal(|ui| {
        ui.label(lang.text("試聴文", "Sample"));
        ui.selectable_value(&mut state.studio.preview_language, PreviewLanguage::Japanese, "日本語");
        ui.selectable_value(&mut state.studio.preview_language, PreviewLanguage::English, "English");
    });
    if !can_test || !paid_preview_is_armed(state, settings, now) {
        state.studio.paid_preview_approval = None;
    }
    let mut action = None;
    if state.studio.paid_preview_approval.is_some() {
        ui.small(lang.text(
            "選んだ固定文を外部の音声APIに1回送ります。料金が発生する場合があります。",
            "One built-in sample will be sent to the external voice API. Charges may apply.",
        ));
        ui.horizontal(|ui| {
            if ui.button(lang.text("この1回の試聴を送信", "Send this one preview")).clicked() {
                action = Some(PreviewAction::Confirm);
            }
            if ui.button(lang.text("キャンセル", "Cancel")).clicked() {
                action = Some(PreviewAction::Decline);
            }
        });
    }
    let probe_running = state.microphone_probe_pending.is_some();
    let remaining_guard = audio_probe_guard_remaining(state, now);
    let test_button = ui.add_enabled(
        can_test && state.studio.paid_preview_approval.is_none(),
        egui::Button::new(if settings.tts_backend == TtsBackend::OpenAi { lang.text("外部API試聴の確認を開く", "Review external voice test") } else { lang.text("音声をテスト", "Test voice") }),
    );
    if std::mem::take(&mut state.studio.jump_to_voice_test) {
        test_button.scroll_to_me(Some(egui::Align::Center));
    }
    if state.audio_muted {
        ui.small(settings.ui_language.text("音声ミュート中はTTSテストを開始できません。", "Voice testing is disabled while muted."));
    }
    if probe_running {
        ui.small("入力レベル確認中は、誤再生防止のためテスト音声を開始できません。");
    } else if !remaining_guard.is_zero() {
        let remaining_seconds = remaining_guard.as_nanos().div_ceil(1_000_000_000);
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        ui.small(format!(
            "誤再生防止のため、音声テストはあと約{remaining_seconds}秒後に利用できます。"
        ));
    }
    #[cfg(target_os = "macos")]
    if settings.tts_backend == TtsBackend::MacOs {
        ui.collapsing(settings.ui_language.text("試聴の読み方と一時保存", "Preview pronunciation and cache"), |ui| {
            ui.add(egui::TextEdit::multiline(&mut state.studio.preview_readings)
                .char_limit(pronunciation::MAX_EDIT_CHARS)
                .desired_rows(1)
                .hint_text("日本語=にほんご"));
            ui.small(settings.ui_language.text(
                "この試聴の固定文だけに適用。読み方は保存しません。",
                "Applies only to the built-in preview sentence. These readings aren't saved.",
            ));
            if ui.button(settings.ui_language.text("試聴キャッシュを消去", "Clear voice preview cache")).clicked() {
                state.status = if let Ok(mut cache) = local_tts_test_cache().lock() {
                    cache.clear();
                    settings.ui_language.text("試聴キャッシュを消去しました。次の試聴は作り直します。", "Preview cache cleared. The next preview will be synthesized again.").to_owned()
                } else {
                    settings.ui_language.text("試聴キャッシュを消去できませんでした。", "Couldn't clear the preview cache.").to_owned()
                };
            }
        });
    }
    if test_button.clicked() && action.is_none() {
        action = Some(PreviewAction::AskOrPlay);
    }
    if let Some(action) = action {
        match apply_preview_action(state, settings, pending_preset, stop_requested, action, now, speak_task) {
            PreviewDecision::Started(characters) => {
                app_events.write(AppEvent::new(
                    "info", "tts", "test_started",
                    serde_json::json!({
                        "backend_route_id": TtsRoute::from_settings(settings).telemetry_id(),
                        "text_characters": characters,
                    }),
                    "TTS単体テストを開始しました",
                ));
            }
            PreviewDecision::InvalidReading => {
                state.status = lang.text("試聴用の読み方を「語=かな」の形式で直してください。", "Enter preview readings in the form word=kana.").to_owned();
            }
            PreviewDecision::Armed | PreviewDecision::Ignored => {}
        }
    }
}

pub(super) fn send_scope(settings: &AppSettings) -> String {
    let language = settings.ui_language;
    let tr = |ja, en| language.text(ja, en);
    let provider = match settings.llm_provider {
        LlmProvider::OpenAiCompatible => tr("OpenAI互換API", "OpenAI-compatible API"),
        LlmProvider::Ollama => "Ollama",
        LlmProvider::MlxLmServer => "MLX-LM / oMLX",
        LlmProvider::Candle => "Candle",
    };
    let target = if settings.llm_provider == LlmProvider::Candle {
        let model = Path::new(configured_llm_endpoint(settings)).file_name()
            .and_then(|name| name.to_str()).map(|name| bounded_profile_label(name, 70))
            .unwrap_or_else(|| tr("未指定", "No model selected").to_owned());
        format!("{provider} / {model}")
    } else if let Some(url) = effective_llm_http_endpoint(settings) {
        let host = bounded_profile_label(url.host_str().unwrap_or_default(), 100);
        let port = url.port_or_known_default().unwrap_or(0);
        let model_id = crate::chat_route_settings::model_id(&settings.model);
        let model = if model_id.is_empty() { tr("未指定", "No model selected").to_owned() }
            else { bounded_profile_label(model_id, 70) };
        use crate::chat_endpoint_guide::Scope;
        let address_scope = match crate::chat_endpoint_guide::scope(&url) {
            Scope::Loopback => tr("実行環境内のループバック", "Loopback in this runtime"),
            Scope::PrivateAddress => tr("プライベートIP・別機器の可能性", "Private IP; may be another device"),
            Scope::RemoteHttps => tr("非ループバックHTTPS・実際の接続先は未確認", "Non-loopback HTTPS; destination unverified"),
            Scope::Other => tr("実際の接続先は未確認", "Destination unverified"),
        };
        format!("{provider} · {}://{host}:{port} / {model} ({address_scope})", url.scheme())
    } else {
        format!("{provider} · {}", tr("接続先が未確認", "Endpoint unverified"))
    };
    let tts = if settings.tts_backend == TtsBackend::OpenAi {
        "。読み上げ時は回答をOpenAIへ送り、料金が発生する場合があります"
    } else { "" };
    let action = if settings.multiline_chat_draft {
        if cfg!(target_os = "macos") { "⌘+Enter" } else { "Ctrl+Enter" }
    } else { "Enter" };
    if language == UiLanguage::English {
        let notice = if settings.tts_backend == TtsBackend::OpenAi {
            " Speech sends the reply to OpenAI and may incur charges."
        } else { "" };
        format!("Next send: {target}. Send or {action} forwards the message, this destination’s history, and the persona. Transcription stays on this computer.{notice}")
    } else {
        format!("次の送信先: {target}。「送信」か{action}で本文・この接続先の履歴・人物設定を送ります{tts}。文字起こしはこのMac内です。")
    }
}

pub(super) fn obs_window_output_guide(ui: &mut egui::Ui, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    ui.small(tr("OBS側で「macOS画面キャプチャ → ウィンドウ」を選び、vomoraのウィンドウだけを指定します。デスクトップ全体は選ばないでください。",
        "In OBS, choose macOS Screen Capture → Window and select only the vomora window, not the whole desktop."));
    ui.small(tr("先に下の「映像専用ビューを固定」を実行します。OBSでは診断ウィンドウを選ばず、カーソル表示をオフにして、非公開プレビューで映り込みを確かめてください。",
        "First lock the video-only view below. Do not capture the diagnostics window. Turn off cursor capture and verify the source in a private OBS preview."));
    ui.small(tr("映像と音声は別経路です。この画面からOBSの受信・録画・配信は操作しません。",
        "Audio and video are separate. These controls do not change OBS reception, recording, or streaming."));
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

const STOP_CHORD: &str = "Control + Option + Shift + M";

fn stop_audio_label(language: UiLanguage) -> &'static str {
    language.text("緊急音声停止", "Stop audio")
}

pub(super) fn stop_shortcut_help(language: UiLanguage) -> String {
    let button = stop_audio_label(language);
    if language == UiLanguage::Japanese {
        format!("このアプリが前面なら、入力中も {STOP_CHORD} または「{button}」を使えます。OSや入力方式がキーを先に処理したらボタンを使ってください。停止結果はアプリ内部の応答です。別アプリが前面のときや応答しない場合は、OBS側で対象音源をミュートしてください。")
    } else {
        format!("While this app is focused, use {STOP_CHORD} or {button}, even while typing. If the OS or input method intercepts the keys, use the button. Status reports the in-app response. If the app is in the background or unresponsive, mute the affected source in OBS.")
    }
}

#[cfg(target_os = "macos")]
fn stop_shortcut_conflict(language: UiLanguage) -> String {
    format!("{STOP_CHORD}: {}", language.text(
        "別のアプリで使用中です。アプリ内の停止は使えます。",
        "Another app already uses this chord. In-app Stop remains available.",
    ))
}

#[test]
fn v0912_v0913_stop_chord_and_action_match_settings_and_bundled_help() {
    let help = include_str!("../HELP.md");
    for locale in [UiLanguage::Japanese, UiLanguage::English] {
        let action = stop_audio_label(locale);
        assert!(help.lines().any(|line| line.contains(action) && line.contains(STOP_CHORD)));
        let tip = stop_shortcut_help(locale);
        assert!(tip.contains(action) && tip.contains(STOP_CHORD));
        #[cfg(target_os = "macos")]
        assert!(stop_shortcut_conflict(locale).starts_with(STOP_CHORD));
    }
}

#[cfg(target_os = "macos")]
impl Studio {
    pub(super) fn observe_global_stop_registration(&mut self, registered: bool, result: Result<(), macos_stop_hotkey::RegistrationError>) {
        self.global_stop_registered = registered;
        self.global_stop_error = result.err();
        self.global_stop_requested = None;
    }
}

pub(super) fn global_stop_options(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = studio;
        ui.small(tr("別アプリ表示中の緊急停止キー登録はmacOSのみ対応。アプリ内の停止は利用できます。",
            "Background emergency shortcut registration is available only on macOS. In-app Stop is available."));
    }
    #[cfg(target_os = "macos")]
    egui::CollapsingHeader::new(tr("別アプリ表示中の緊急停止（任意）", "Emergency stop in the background (optional)"))
        .id_salt("settings-audio-background-stop").open(settings_bulk_override(studio, Page::Audio)).show(ui, |ui| {
        use macos_stop_hotkey::RegistrationError;
        let pending = studio.global_stop_requested;
        let next_action = if studio.global_stop_registered { tr("登録を解除する", "Unregister shortcut") }
            else { tr("今回だけ登録する", "Register for this session") };
        ui.small(format!("{STOP_CHORD}: {}", background_chord_status(true, studio.global_stop_registered, language)));
        if ui.add_enabled(pending.is_none(), egui::Button::new(next_action)).clicked() {
            studio.global_stop_requested = Some(!studio.global_stop_registered);
        }
        if pending.is_some() {
            ui.small(tr("切替を要求しました。登録の結果を待っています。", "Change requested. Waiting for the registration result."));
        }
        ui.small(tr("再起動時は未登録です。アプリが応答しない場合はOBS側の対象音源をミュートしてください。",
            "Not registered after restart. If the app is unresponsive, mute the affected source in OBS."));
        if let Some(error) = &studio.global_stop_error {
            let message = match error {
                RegistrationError::Contended => stop_shortcut_conflict(language),
                RegistrationError::Other(code) => format!("{} ({code})", tr("macOSへの登録に失敗。アプリ内の停止は使えます。", "Could not register with macOS. In-app Stop remains available.")),
                RegistrationError::Unregister(code) => format!("{} ({code})", tr("登録を解除できません。閉じると解除されます。", "Could not unregister. Quit this app to release the hotkey.")),
            };
            ui.small(message);
        }
    });
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn v0926_failed_background_registration_keeps_observed_state() {
    let mut studio = Studio { global_stop_requested: Some(true), ..Default::default() };
    studio.observe_global_stop_registration(false, Err(macos_stop_hotkey::RegistrationError::Contended));
    assert!(!studio.global_stop_registered && studio.global_stop_requested.is_none());
    assert!(matches!(studio.global_stop_error, Some(macos_stop_hotkey::RegistrationError::Contended)));
    studio.observe_global_stop_registration(true, Ok(()));
    studio.observe_global_stop_registration(true, Err(macos_stop_hotkey::RegistrationError::Unregister(1)));
    assert!(studio.global_stop_registered && studio.global_stop_requested.is_none());
}

fn stop_button(ui: &mut egui::Ui, language: UiLanguage) -> egui::Response {
    let response = ui.push_id("emergency-stop-button", |ui| {
        ui.add_sized([110., 30.], egui::Button::new(egui::RichText::new(stop_audio_label(language)).strong()))
    }).inner.on_hover_text(language.text(
        "入力中も使えます。現在の発話・BGMと回答待ちの読み上げを停止します。",
        "Stops current speech, background music, and pending speech. Works while typing.",
    ));
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect.shrink(2.0), 2.0,
            egui::Stroke::new(2.0, ui.visuals().text_color()), egui::StrokeKind::Inside);
    }
    response
}

pub(super) fn single_button_activation(response: &egui::Response) -> bool {
    if response.clicked_by(egui::PointerButton::Primary) { return true; }
    if !response.clicked() { return false; }
    response.ctx.input(|input| {
        let key_repeat = |event: &egui::Event, repeated| matches!(event, egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat, ..
        } if *repeat == repeated);
        !input.events.iter().any(|event| key_repeat(event, true))
            || input.events.iter().any(|event| key_repeat(event, false))
    })
}

fn stop_history_lines(state: &ChatState, bgm: &BgmState, now: Instant, language: UiLanguage) -> [Option<String>; 2] {
    [
        state.emergency_speech_stop.localized_label(now, language).map(|label|
            format!("{}: {label}", language.text("前回の発話停止", "Last speech stop"))),
        bgm.emergency_bgm_stop.localized_label(now, language).map(|label|
            format!("{}: {label}", language.text("前回のBGM停止", "Last background music stop"))),
    ]
}

pub(super) fn pinned_stop_controls(ui: &mut egui::Ui, state: &ChatState, language: UiLanguage) -> (egui::Response, bool) {
    let tr = |ja, en| language.text(ja, en);
    ui.horizontal_wrapped(|ui| {
        let stop = stop_button(ui, language);
        let toggle = ui.add_sized([112., 30.], egui::Button::new(if state.audio_muted { tr("ミュート解除", "Unmute") } else { tr("ミュート固定", "Keep muted") }))
            .on_hover_text(tr("発話とBGMを停止し、新しい出力を止めます。次回起動の設定にも保存します。", "Stops audio and prevents new playback. Saves the mute preference for next launch."));
        (stop, toggle.clicked())
    }).inner
}

pub(super) fn stop_status(ui: &mut egui::Ui, state: &ChatState, bgm: &BgmState, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    ui.small(if state.audio_muted { tr("ミュート中 · 新しい発話とBGMを停止", "Muted: no new speech or background music") } else {
        tr("緊急停止は今回のみ。新しい音声も止めるにはミュート固定。", "Stop affects current playback only. Keep muted also blocks new audio.")
    });
    ui.horizontal_wrapped(|ui| {
        for label in stop_history_lines(state, bgm, Instant::now(), language).into_iter().flatten() {
            ui.small(label);
        }
    });
}

#[cfg(test)]
fn stop_controls(ui: &mut egui::Ui, state: &ChatState, bgm: &BgmState, language: UiLanguage) -> (egui::Response, bool) {
    let result = pinned_stop_controls(ui, state, language);
    stop_status(ui, state, bgm, language);
    result
}

pub(super) fn inspector_heading(ui: &mut egui::Ui, title: &str, level: usize) -> egui::Response {
    let response = ui.add(egui::Label::new(egui::RichText::new(title).heading())
        .sense(egui::Sense::focusable_noninteractive()).selectable(false));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(title);
        node.set_level(level);
    });
    response
}

pub(super) fn diagnostics_checkbox(ui: &mut egui::Ui, open: &mut bool, language: UiLanguage) -> egui::Response {
    ui.checkbox(open, language.text("診断ログ", "Diagnostics"))
}

pub(super) fn begin_inspector_page(studio: &mut Studio, page: Page, reset: bool) -> Option<f32> {
    // Heading observations are computed anew in the current scroll body.
    studio.inspector_section = None;
    let restore = studio.inspector_restore_scroll.take().filter(|(from, _)| *from == page).map(|(_, offset)| offset);
    if reset { Some(0.0) } else { restore }
}

pub(super) fn remember_inspector_scroll(studio: &mut Studio, page: Page, offset: f32) {
    studio.inspector_last_scroll = Some((page, offset));
}

pub(super) fn mark_settings_section(ui: &egui::Ui, studio: &mut Studio, page: Page, section: GuideStep, heading: &egui::Response) {
    if heading.rect.top() <= ui.clip_rect().top() + 4.0 {
        studio.inspector_section = Some((page, section));
    }
}

fn section_context(studio: &Studio, language: UiLanguage) -> String {
    let page = studio.page;
    match studio.inspector_section.filter(|(owner, _)| *owner == page).map(|(_, section)| section) {
        None => page.label(language).into(),
        Some(section) => format!("{} › {}", page.label(language), match section {
            GuideStep::Avatar => language.text("アバター", "Avatar"),
            GuideStep::Voice => language.text("音声入出力", "Audio input and output"),
            GuideStep::Chat => language.text("ローカルAI", "Local AI"),
        }),
    }
}

pub(super) fn sticky_settings_section(ui: &mut egui::Ui, studio: &Studio, language: UiLanguage) {
    ui.small(section_context(studio, language));
}

fn open_settings_result(studio: &mut Studio, target: GuideStep) {
    let origin = studio.inspector_last_scroll.filter(|(page, _)| *page == studio.page).unwrap_or((studio.page, 0.0));
    studio.settings_origin = Some(origin);
    studio.page = target.page();
    studio.guide_jump = (target != GuideStep::Voice).then_some(target);
    studio.jump_to_voice_test = target == GuideStep::Voice;
}

fn settings_back(studio: &mut Studio) -> bool {
    let Some(origin) = studio.settings_origin.take() else { return false };
    studio.page = origin.0;
    studio.inspector_restore_scroll = Some(origin);
    studio.guide_jump = None;
    studio.jump_to_voice_test = false;
    true
}

pub(super) fn settings_back_button(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage) {
    if studio.settings_origin.is_some() && ui.button(language.text("検索前の設定位置に戻る", "Back to previous settings position")).clicked() {
        settings_back(studio);
    }
}

#[derive(Debug, Eq, PartialEq)]
enum SettingsSearchResult { Overview, ZeroMatches, Found(GuideStep), Unavailable }

fn settings_search_result(query: &str, ready: bool) -> SettingsSearchResult {
    if !ready { return SettingsSearchResult::Unavailable; }
    if query.trim().is_empty() { return SettingsSearchResult::Overview; }
    guide_help_target(query).map_or(SettingsSearchResult::ZeroMatches, SettingsSearchResult::Found)
}

pub(super) fn settings_bulk_override(studio: &Studio, page: Page) -> Option<bool> {
    studio.inspector_bulk_action.filter(|(owner, _)| *owner == page).map(|(_, open)| open)
}

fn set_settings_bulk(studio: &mut Studio, page: Page, open: bool) {
    studio.inspector_bulk_action = Some((page, open));
}

pub(super) fn settings_bulk_buttons(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage) {
    let page = studio.page;
    ui.horizontal_wrapped(|ui| {
        if ui.small_button(language.text("このタブの案内を展開", "Expand this tab’s help")).clicked() {
            set_settings_bulk(studio, page, true);
        }
        if ui.small_button(language.text("このタブの案内を閉じる", "Collapse this tab’s help")).clicked() {
            set_settings_bulk(studio, page, false);
        }
    });
}

pub(super) fn clear_inspector_bulk(studio: &mut Studio) {
    studio.inspector_bulk_action = None;
}

pub(super) fn inspector_page_changed(studio: &mut Studio, page: Page, ctx: &egui::Context) -> bool {
    let previous = studio.inspector_rendered_page.replace(page);
    if previous.is_some_and(|from| from != page) {
        ctx.memory_mut(|memory| {
            if let Some(id) = memory.focused() { memory.surrender_focus(id); }
        });
        true
    } else { false }
}

fn settings_unsaved_lines(studio: &Studio, settings: &AppSettings, language: UiLanguage) -> [Option<&'static str>; 3] {
    [
        settings.ui_language_session_only.then(|| language.text(
            "表示言語を保存できませんでした。変更は今回だけです。", "Display language was not saved. This session only.")),
        studio.preset_save_failed.then(|| language.text(
            "配信セットは適用済みですが保存できませんでした。", "The show preset was applied but not saved.")),
        studio.expression_shortcut_draft.as_ref().is_some_and(|draft| draft.base != draft.proposed).then(|| language.text(
            "表情キーに未保存の変更があります。", "Expression shortcuts have unsaved changes.")),
    ]
}

pub(super) fn settings_error_overview(ui: &mut egui::Ui, studio: &mut Studio, present: bool, language: UiLanguage) {
    if present {
        ui.horizontal_wrapped(|ui| {
            let text = language.text("設定状態: 要確認", "Settings need attention");
            let summary = ui.strong(text);
            ui.ctx().accesskit_node_builder(summary.id, |node| node.set_label(text));
            if ui.button(language.text("詳細へ", "Go to details")).clicked() {
                studio.settings_error_jump = true;
            }
        });
    } else {
        studio.settings_error_jump = false;
    }
}

#[test]
fn v0960_narrow_error_overview_keeps_summary_and_open_detail_action_visible() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut studio = Studio::default();
    let out = ctx.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(180., 110.))), ..Default::default() },
        |ui| {
            let overview = ui.group(|ui| settings_error_overview(ui, &mut studio, true, UiLanguage::English));
            assert!(ui.clip_rect().contains_rect(overview.response.rect));
        });
    let tree = out.platform_output.accesskit_update.unwrap();
    assert!(tree.nodes.iter().any(|(_, n)| n.label() == Some("Settings need attention")));
    assert!(tree.nodes.iter().any(|(_, n)| n.label() == Some("Go to details")));
    assert!(!studio.settings_error_jump);
}

pub(super) fn settings_repair_help_text() -> &'static str {
    include_str!("../HELP.md").split("## 壊れた設定を復旧 / Recover unreadable settings")
        .nth(1).and_then(|rest| rest.split("## 権限と持ち運び").next()).map(str::trim).unwrap_or("")
}

pub(super) fn settings_repair_help(ui: &mut egui::Ui, language: UiLanguage) {
    ui.collapsing(language.text("同梱ヘルプ: 壊れた設定を復旧", "Bundled help: recover unreadable settings"), |ui| {
        let text = settings_repair_help_text();
        if text.is_empty() {
            ui.small(language.text("同梱のHELP.mdを確認してください。", "Open the bundled HELP.md."));
        } else {
            guide_wrapped_text(ui, text);
        }
    });
}

pub(super) fn try_reviewed_settings_save(
    pending: &mut Option<AppSettings>, path: &Path,
    persist: impl FnOnce(&AppSettings, &Path) -> Result<(), String>,
) -> Result<bool, String> {
    let Some(snapshot) = pending.as_ref() else { return Ok(false) };
    persist(snapshot, path)?;
    pending.take();
    Ok(true)
}

#[test]
fn v0968_failed_save_keeps_same_draft_then_one_success_consumes_retry() {
    let mut pending = Some(AppSettings { model: "fixture-reviewed".into(), ..Default::default() });
    let fixture = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
    let path = fixture.audio();
    let result = try_reviewed_settings_save(&mut pending, &path, |snapshot, target| {
        assert_eq!(snapshot.model, "fixture-reviewed");
        assert_eq!(target, path);
        Err("synthetic write denial".into())
    });
    assert!(result.is_err() && pending.is_some() && !path.exists());
    assert_eq!(try_reviewed_settings_save(&mut pending, &path, AppSettings::save_to_path), Ok(true));
    assert_eq!(try_reviewed_settings_save(&mut pending, &path, |_, _| panic!("committed draft cannot be saved twice")), Ok(false));
    assert_eq!(decode_settings(&std::fs::read(&path).unwrap()).unwrap().model, "fixture-reviewed");
}

pub(super) fn settings_unsaved_notice(ui: &mut egui::Ui, studio: &Studio, settings: &AppSettings, language: UiLanguage) {
    for line in settings_unsaved_lines(studio, settings, language).into_iter().flatten() {
        guide_wrapped_text(ui, line);
    }
}

pub(super) fn settings_help_search(ui: &mut egui::Ui, studio: &mut Studio, language: UiLanguage, ready: bool) {
    let page = studio.page;
    egui::CollapsingHeader::new(language.text("設定の検索", "Search settings"))
        .id_salt(("settings-help-search", page.key())).open(settings_bulk_override(studio, page))
        .show(ui, |ui| {
            ui.add_enabled(ready, egui::TextEdit::singleline(&mut studio.settings_query)
                .id_salt("settings-local-query").char_limit(64)
                .hint_text(language.text("例：ローカルAI、voice test", "Try Local AI or 音声テスト")));
            if !studio.settings_query.is_empty()
                && ui.button(language.text("検索を解除して全件表示", "Clear search and show all")).clicked()
            { studio.settings_query.clear(); }
            match settings_search_result(&studio.settings_query, ready) {
                SettingsSearchResult::Found(step) => {
                    if guide_step_button(ui, step, language, false).clicked() { open_settings_result(studio, step); }
                }
                SettingsSearchResult::ZeroMatches =>
                    { ui.small(language.text("一致する設定は0件です。検索を解除すると全件表示します。", "No matching settings. Clear the search to show all.")); }
                SettingsSearchResult::Overview => {
                    for step in GuideStep::ALL {
                        ui.push_id(step.page().key(), |ui| {
                            if guide_step_button(ui, step, language, false).clicked() { open_settings_result(studio, step); }
                        });
                    }
                }
                SettingsSearchResult::Unavailable =>
                    { ui.small(language.text("設定を読み込めないため検索できません。", "Settings could not be loaded; search is unavailable.")); }
            }
        });
}

#[test]
fn v0955_search_distinguishes_empty_zero_and_unavailable() {
    use SettingsSearchResult::*;
    let mut query = "unmatched".to_owned();
    assert_eq!(settings_search_result(&query, true), ZeroMatches);
    assert_eq!(settings_search_result(&query, false), Unavailable);
    query.clear();
    assert_eq!(settings_search_result(&query, true), Overview);
    assert_eq!(settings_search_result("VOICE TEST", true), Found(GuideStep::Voice));
}

#[test]
fn v0956_bulk_affects_only_owner_tab_settings_groups() {
    let mut studio = Studio::default();
    set_settings_bulk(&mut studio, Page::Advanced, true);
    assert_eq!(settings_bulk_override(&studio, Page::Advanced), Some(true));
    assert_eq!(settings_bulk_override(&studio, Page::Basic), None);
    assert_eq!(settings_bulk_override(&studio, Page::Audio), None);
    set_settings_bulk(&mut studio, Page::Advanced, false);
    assert_eq!(settings_bulk_override(&studio, Page::Advanced), Some(false));
    clear_inspector_bulk(&mut studio);
    assert_eq!(settings_bulk_override(&studio, Page::Advanced), None);
}

#[test]
fn v0957_tab_switch_drops_hidden_text_focus_and_tab_moves_inside_new_page() {
    let ctx = egui::Context::default();
    let mut studio = Studio::default();
    let mut old = String::from("old input");
    let mut new_control = None;
    for index in 0..=3 {
        let mut raw = egui::RawInput::default();
        if index == 2 {
            raw.events.push(egui::Event::Key { key: egui::Key::Tab, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        }
        let _ = ctx.run_ui(raw, |ui| {
            if index == 0 {
                inspector_page_changed(&mut studio, Page::Basic, ui.ctx());
                ui.text_edit_singleline(&mut old).request_focus();
            } else {
                let changed = inspector_page_changed(&mut studio, Page::Advanced, ui.ctx());
                let heading = inspector_heading(ui, "Advanced", 1);
                if changed { heading.request_focus(); }
                new_control = Some(ui.button("New tab’s first control").id);
            }
        });
    }
    assert_eq!(ctx.memory(|memory| memory.focused()), new_control);
    assert_eq!(old, "old input");
}

#[test]
fn v0958_zero_results_keep_real_unsaved_state_visible() {
    let mut settings = AppSettings::default();
    let mut studio = Studio { settings_query: "missing".into(), ..Default::default() };
    assert_eq!(settings_search_result(&studio.settings_query, true), SettingsSearchResult::ZeroMatches);
    settings.change_display_language(UiLanguage::English, |_| Err("fixture".into()));
    studio.preset_save_failed = true;
    edit_expression_shortcut(&mut studio.expression_shortcut_draft, &settings.expression_hotkeys,
        FaceExpression::Happy, Some(ExpressionHotkey::F1));
    let notices = settings_unsaved_lines(&studio, &settings, UiLanguage::English);
    assert!(notices.iter().all(Option::is_some));
    studio.settings_query.clear();
    assert_eq!(settings_unsaved_lines(&studio, &settings, UiLanguage::English), notices);
}

pub(super) fn inspector_scroll_at<R>(ui: &mut egui::Ui, page: Page, offset: Option<f32>, body: impl FnOnce(&mut egui::Ui) -> R)
    -> egui::scroll_area::ScrollAreaOutput<R>
{
    let area = egui::ScrollArea::vertical().id_salt(("aivtuber_inspector_scroll", page.key())).auto_shrink([false, false]);
    let area = if let Some(offset) = offset { area.vertical_scroll_offset(offset) } else { area };
    area.show(ui, body)
}

#[cfg(test)]
fn inspector_scroll<R>(ui: &mut egui::Ui, page: Page, top: bool, body: impl FnOnce(&mut egui::Ui) -> R)
    -> egui::scroll_area::ScrollAreaOutput<R>
{
    inspector_scroll_at(ui, page, top.then_some(0.0), body)
}

#[test]
fn v0952_sticky_heading_never_reuses_another_tab_context() {
    let mut studio = Studio { page: Page::Advanced, inspector_section: Some((Page::Advanced, GuideStep::Chat)), ..Default::default() };
    assert_eq!(section_context(&studio, UiLanguage::English), "Advanced › Local AI");
    // Scroll frames may preserve the breadcrumb, but a page change may not.
    studio.page = Page::Audio;
    assert_eq!(section_context(&studio, UiLanguage::English), "Audio");
    begin_inspector_page(&mut studio, Page::Audio, false);
    assert!(studio.inspector_section.is_none());
}

#[test]
fn v0953_search_jump_back_restores_origin_page_and_scroll_once() {
    let mut studio = Studio::default();
    remember_inspector_scroll(&mut studio, Page::Basic, 187.0);
    open_settings_result(&mut studio, GuideStep::Chat);
    assert_eq!(studio.page, Page::Advanced);
    assert_eq!(studio.guide_jump, Some(GuideStep::Chat));
    remember_inspector_scroll(&mut studio, Page::Advanced, 400.0);
    assert!(settings_back(&mut studio));
    assert_eq!(studio.page, Page::Basic);
    assert_eq!(begin_inspector_page(&mut studio, Page::Basic, false), Some(187.0));
    assert_eq!(begin_inspector_page(&mut studio, Page::Basic, false), None);
    assert!(studio.guide_jump.is_none());
}

#[test]
fn v0954_settings_search_is_session_only() {
    let settings = AppSettings { ui_language: UiLanguage::English, ..Default::default() };
    let studio = Studio { settings_query: "voice test".into(), ..Default::default() };
    assert_eq!(guide_help_target(&studio.settings_query), Some(GuideStep::Voice));
    let bytes = serde_json::to_vec(&settings).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("voice test"));
    assert_eq!(decode_settings(&bytes).unwrap().ui_language, UiLanguage::English);
    assert!(Studio::default().settings_query.is_empty());
}

#[test]
fn v0940_inspector_tree_exposes_ordered_heading_hierarchy() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut ids = Vec::new();
    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        ids.push(inspector_heading(ui, "General", 1).id);
        ids.push(inspector_heading(ui, "Avatar", 2).id);
        ids.push(inspector_heading(ui, "Local AI", 2).id);
    });
    let tree = output.platform_output.accesskit_update.unwrap();
    for (id, title, level) in [
        (ids[0], "General", 1), (ids[1], "Avatar", 2), (ids[2], "Local AI", 2),
    ] {
        let (_, node) = tree.nodes.iter().find(|(node_id, _)| *node_id == id.accesskit_id()).unwrap();
        assert_eq!(node.role(), egui::accesskit::Role::Heading);
        assert_eq!(node.label(), Some(title));
        assert_eq!(node.level(), Some(level));
    }
}

#[test]
fn v0941_diagnostics_checkbox_label_edge_does_not_toggle_neighbor() {
    let ctx = egui::Context::default();
    let mut diagnostics = false;
    let mut neighbor = false;
    let mut pos = egui::Pos2::ZERO;
    for step in 0..3 {
        let mut input = egui::RawInput::default();
        if step > 0 {
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                pressed: step == 1, modifiers: egui::Modifiers::NONE });
        }
        let _ = ctx.run_ui(input, |ui| {
            let target = diagnostics_checkbox(ui, &mut diagnostics, UiLanguage::English);
            let other = ui.checkbox(&mut neighbor, "Unrelated checkbox");
            if step == 0 {
                pos = egui::pos2(target.rect.right() - 1.0, target.rect.center().y);
                assert!(target.rect.contains(pos) && !other.rect.contains(pos));
            }
        });
    }
    assert!(diagnostics);
    assert!(!neighbor);
}

#[test]
fn v0942_stop_stays_above_scrolled_settings_at_two_viewport_sizes() {
    let ctx = egui::Context::default();
    let state = ChatState::default();
    let mut stop_id = None;
    for size in [egui::vec2(320.0, 125.0), egui::vec2(610.0, 490.0)] {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
        let _ = ctx.run_ui(input, |ui| {
            let (stop, _) = pinned_stop_controls(ui, &state, UiLanguage::English);
            let scroll = inspector_scroll(ui, Page::Basic, false, |ui| { ui.add_space(2_000.0); });
            assert!(ui.clip_rect().contains_rect(stop.rect));
            assert!(scroll.inner_rect.top() >= stop.rect.bottom());
            assert!(stop.rect.top() < 30.0);
            if let Some(id) = stop_id { assert_eq!(id, stop.id); } else { stop_id = Some(stop.id); }
        });
    }
}

#[test]
fn v0943_v0944_tabs_restore_independent_positions_and_top_keeps_edits() {
    let ctx = egui::Context::default();
    let mut state = ChatState { draft: "existing draft".to_owned(), ..Default::default() };
    let pages = [Page::Basic, Page::Audio, Page::Advanced];
    let mut stored_ids = Vec::new();
    let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(350.0, 190.0))), ..Default::default() };
    for (index, page) in pages.into_iter().enumerate() {
        let _ = ctx.run_ui(input(), |ui| {
            let scroll = inspector_scroll(ui, page, false, |ui| { ui.add_space(2_000.0); });
            let mut saved = scroll.state;
            saved.offset.y = (index + 1) as f32 * 80.0;
            saved.store(ui.ctx(), scroll.id);
            stored_ids.push(scroll.id);
        });
    }
    assert!(stored_ids[0] != stored_ids[1] && stored_ids[1] != stored_ids[2]);
    for (page, top, expected) in [(Page::Audio, false, 160.0), (Page::Advanced, false, 240.0),
        (Page::Basic, false, 80.0), (Page::Audio, true, 0.0), (Page::Advanced, false, 240.0),
        (Page::Basic, false, 80.0), (Page::Audio, false, 0.0)]
    {
        state.studio.page = page;
        let _ = ctx.run_ui(input(), |ui| {
            assert_eq!(inspector_scroll(ui, state.studio.page, top, |ui| { ui.add_space(2_000.0); }).state.offset.y, expected);
        });
        assert_eq!(state.studio.page, page);
        assert_eq!(state.draft, "existing draft");
    }
}

const SHORTCUT_FACES: [FaceExpression; 5] = [
    FaceExpression::Happy, FaceExpression::Angry, FaceExpression::Sad,
    FaceExpression::Relaxed, FaceExpression::Surprised,
];

fn expression_shortcut_action(face: FaceExpression, language: UiLanguage) -> &'static str {
    if language == UiLanguage::Japanese { return face.label(); }
    match face {
        FaceExpression::Happy => "Happy",
        FaceExpression::Angry => "Angry",
        FaceExpression::Sad => "Sad",
        FaceExpression::Relaxed => "Relaxed",
        FaceExpression::Surprised => "Surprised",
        FaceExpression::Neutral => "Neutral",
        FaceExpression::Blink => "Blink",
    }
}

struct ExpressionShortcutDraft {
    base: ExpressionHotkeys,
    proposed: ExpressionHotkeys,
    edited: Vec<FaceExpression>,
    origin: Option<egui::Id>,
}

#[derive(Clone, Copy)]
struct ExpressionShortcutUndo {
    face: FaceExpression,
    previous: Option<ExpressionHotkey>,
    applied: Option<ExpressionHotkey>,
}

impl ExpressionShortcutDraft {
    fn edit(&mut self, face: FaceExpression, key: Option<ExpressionHotkey>) {
        self.proposed.set(face, key);
        self.edited.retain(|previous| *previous != face);
        self.edited.push(face);
    }

    fn last_change(&self) -> Option<ExpressionShortcutUndo> {
        self.edited.iter().rev().find_map(|&face| {
            let previous = self.base.get(face);
            let applied = self.proposed.get(face);
            (previous != applied).then_some(ExpressionShortcutUndo { face, previous, applied })
        })
    }

    fn conflict(&self) -> Option<(ExpressionHotkey, FaceExpression, FaceExpression)> {
        for (index, face) in SHORTCUT_FACES.into_iter().enumerate() {
            let Some(key) = self.proposed.get(face) else { continue };
            if let Some(&owner) = SHORTCUT_FACES[..index].iter().find(|&&other| self.proposed.get(other) == Some(key)) {
                return Some((key, owner, face));
            }
        }
        None
    }
}

fn edit_expression_shortcut(
    draft: &mut Option<ExpressionShortcutDraft>, active: &ExpressionHotkeys,
    face: FaceExpression, key: Option<ExpressionHotkey>,
) {
    draft.get_or_insert_with(|| ExpressionShortcutDraft { base: active.clone(), proposed: active.clone(), edited: Vec::new(), origin: None }).edit(face, key);
}

#[derive(Debug, Eq, PartialEq)]
enum ExpressionShortcutApplyError { Stale, Conflict, SaveFailed }

fn finish_expression_shortcuts(
    draft: &mut Option<ExpressionShortcutDraft>, active: &mut ExpressionHotkeys, confirm: bool,
    persist: impl FnOnce(&ExpressionHotkeys) -> Result<(), String>,
) -> Result<bool, ExpressionShortcutApplyError> {
    if !confirm { draft.take(); return Ok(false); }
    let Some(candidate) = draft.as_ref() else { return Ok(false) };
    if candidate.base != *active { return Err(ExpressionShortcutApplyError::Stale); }
    if candidate.conflict().is_some() { return Err(ExpressionShortcutApplyError::Conflict); }
    if candidate.proposed == *active { draft.take(); return Ok(false); }
    persist(&candidate.proposed).map_err(|_| ExpressionShortcutApplyError::SaveFailed)?;
    *active = draft.take().expect("draft was validated before saving").proposed;
    Ok(true)
}

fn undo_expression_shortcut(
    undo: &mut Option<ExpressionShortcutUndo>, active: &mut ExpressionHotkeys,
    persist: impl FnOnce(&ExpressionHotkeys) -> Result<(), String>,
) -> Result<bool, ExpressionShortcutApplyError> {
    let Some(entry) = *undo else { return Ok(false) };
    if active.get(entry.face) != entry.applied { return Err(ExpressionShortcutApplyError::Stale); }
    let mut candidate = active.clone();
    candidate.set(entry.face, entry.previous);
    if candidate.has_conflicts() { return Err(ExpressionShortcutApplyError::Conflict); }
    persist(&candidate).map_err(|_| ExpressionShortcutApplyError::SaveFailed)?;
    *active = candidate;
    undo.take();
    Ok(true)
}

fn restore_expression_shortcut_focus(ctx: &egui::Context, origin: Option<egui::Id>, closed: bool) {
    if closed && let Some(origin) = origin {
        ctx.memory_mut(|memory| memory.request_focus(origin));
    }
}

fn expression_shortcut_confirm_button(ui: &mut egui::Ui, enabled: bool, language: UiLanguage) -> egui::Response {
    ui.push_id("apply-expression-keys", |ui| ui.add_enabled(enabled, egui::Button::new(
        language.text("表情キーを適用・保存", "Apply and save expression keys"),
    ))).inner
}

fn expression_shortcut_combo(ui: &mut egui::Ui, face: FaceExpression, selected: &mut Option<ExpressionHotkey>, language: UiLanguage) -> egui::Response {
    let tr = |ja, en| language.text(ja, en);
    egui::ComboBox::from_id_salt(("expression-hotkey", face.label()))
        .selected_text(selected.map_or(tr("未割当", "Unassigned"), ExpressionHotkey::label))
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, tr("未割当にする", "Set unassigned"));
            for key in ExpressionHotkey::ALL { ui.selectable_value(selected, Some(key), key.label()); }
        }).response
}

#[test]
fn v0931_reconfirming_same_key_does_not_write_or_emit_change() {
    let mut active = ExpressionHotkeys::default();
    let mut draft = None;
    let mut writes = 0;
    let mut changes = 0;
    for _ in 0..3 {
        edit_expression_shortcut(&mut draft, &active, FaceExpression::Happy, Some(ExpressionHotkey::F1));
        changes += usize::from(finish_expression_shortcuts(&mut draft, &mut active, true, |_| {
            writes += 1;
            Ok(())
        }).unwrap());
    }
    assert_eq!((writes, changes), (1, 1));
}

#[test]
fn v0932_reverse_tab_moves_through_editor_and_out_to_previous_control() {
    let context = egui::Context::default();
    let mut ids = Vec::new();
    let mut expected = Vec::new();
    for step in 0..=12 {
        let mut input = egui::RawInput::default();
        if step % 2 == 1 {
            input.events.push(egui::Event::Key {
                key: egui::Key::Tab, physical_key: None, pressed: true, repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            });
        } else if step > 0 {
            input.events.push(egui::Event::Key {
                key: egui::Key::Tab, physical_key: None, pressed: false, repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            });
        }
        let _ = context.run_ui(input, |ui| {
            let mut frame = vec![ui.button("Before shortcuts").id];
            for face in SHORTCUT_FACES {
                frame.push(expression_shortcut_combo(ui, face, &mut None, UiLanguage::English).id);
            }
            let apply = expression_shortcut_confirm_button(ui, true, UiLanguage::English);
            frame.push(apply.id);
            if step == 0 {
                apply.request_focus();
                ids = frame;
                expected = ids[..ids.len()-1].iter().rev().copied().collect();
            } else {
                assert_eq!(frame, ids);
            }
        });
        if step > 0 && step % 2 == 0 {
            assert_eq!(context.memory(|memory| memory.focused()), Some(expected[step / 2 - 1]));
        }
    }
}

pub(super) fn expression_shortcut_editor(ui: &mut egui::Ui, state: &mut ChatState, settings: &mut AppSettings, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    let draft = &mut state.studio.expression_shortcut_draft;
    let undo = &mut state.studio.expression_shortcut_undo;
    let popup_was_open = egui::Popup::is_any_open(ui.ctx());
    let mut owned_focus = false;
    ui.label(tr("表情ショートカット（F1〜F5）", "Expression shortcuts (F1–F5)"));
    for face in SHORTCUT_FACES {
        let active = settings.expression_hotkeys.get(face);
        let before = draft.as_ref().map_or(active, |edit| edit.proposed.get(face));
        let mut selected = before;
        let combo = ui.horizontal_wrapped(|ui| {
            ui.label(expression_shortcut_action(face, language));
            let response = expression_shortcut_combo(ui, face, &mut selected, language);
            if before != active {
                ui.small(format!("{}: {}", tr("有効な割当", "Active"),
                    active.map_or(tr("未割当", "Unassigned"), ExpressionHotkey::label)));
            }
            response
        }).inner;
        owned_focus |= combo.has_focus() || combo.lost_focus();
        if selected != before {
            edit_expression_shortcut(draft, &settings.expression_hotkeys, face, selected);
            if let Some(candidate) = draft.as_mut() { candidate.origin = Some(combo.id); }
        }
    }
    if let Some(candidate) = draft.as_ref() {
        let conflict = candidate.conflict();
        if let Some((key, a, b)) = conflict {
            ui.colored_label(egui::Color32::LIGHT_RED, format!("{} {}: {} / {}",
                key.label(), tr("が重複", "is assigned to both"), expression_shortcut_action(a, language),
                expression_shortcut_action(b, language)));
        }
        let stale = candidate.base != settings.expression_hotkeys;
        if stale { ui.small(tr("有効な割当が別の操作で変更されました。取り消して選び直してください。",
            "Active assignments changed. Cancel and choose again.")); }
        ui.small(tr("適用して保存するまでは旧キーが有効です。", "Old assignments stay active until you apply and save."));
        let apply = expression_shortcut_confirm_button(ui, conflict.is_none() && !stale, language);
        let cancel = ui.button(tr("割当の変更を取り消す", "Cancel shortcut changes"));
        owned_focus |= apply.has_focus() || cancel.has_focus() || apply.lost_focus() || cancel.lost_focus();
        let escape = owned_focus && !popup_was_open && !egui::Popup::is_any_open(ui.ctx())
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let close_without_apply = cancel.clicked() || escape;
        let commit = single_button_activation(&apply) && !close_without_apply;
        if commit || close_without_apply {
            let origin = candidate.origin;
            let last_change = candidate.last_change();
            let result = finish_expression_shortcuts(draft, &mut settings.expression_hotkeys, commit, AppSettings::save_expression_hotkeys);
            restore_expression_shortcut_focus(ui.ctx(), origin, result.is_ok());
            if result == Ok(true) { *undo = last_change; }
            state.status = match result {
                Ok(true) => tr("表情キーを適用して保存しました。", "Expression shortcuts applied and saved."),
                Ok(false) => tr("割当は変更していません。", "Active assignments are unchanged."),
                Err(ExpressionShortcutApplyError::SaveFailed) => tr("保存できません。旧キーは有効で、候補は保持しています。",
                    "Could not save. Old assignments remain active; your draft is kept."),
                Err(_) => tr("候補を確認してください。旧キーは変更していません。", "Review the draft. Active assignments have not changed."),
            }.into();
        }
    } else if let Some(entry) = *undo {
        let response = ui.button(format!("{}: {}", tr("最後の表情キー変更を戻す", "Undo last expression key change"),
            expression_shortcut_action(entry.face, language)));
        if single_button_activation(&response) {
            state.status = match undo_expression_shortcut(undo, &mut settings.expression_hotkeys, AppSettings::save_expression_hotkeys) {
                Ok(true) => tr("最後の1件だけ戻しました。", "Reverted only the last assignment."),
                Ok(false) => tr("戻せる変更はありません。", "No assignment to undo."),
                Err(_) => tr("元に戻せません。現在の割当は変更していません。", "Could not undo; current assignments are unchanged."),
            }.into();
        }
    }
    ui.small(tr("入力欄がキーを処理中は発火しません。F1〜F5はファンクションキーの位置を示し、機種によりFn/地球儀キーが必要です。",
        "Shortcuts are inactive while text input captures keys. F1–F5 use physical function keys; some keyboards require Fn or Globe."));
}

#[test]
fn v0920_conflicts_and_write_failures_do_not_activate_or_discard_candidates() {
    use ExpressionHotkey::*;
    use FaceExpression::*;
    use ExpressionShortcutApplyError::*;
    let mut active = ExpressionHotkeys::default();
    active.set(Happy, Some(F1));
    let mut draft = None;
    edit_expression_shortcut(&mut draft, &active, Sad, Some(F1));
    assert_eq!(draft.as_ref().unwrap().conflict(), Some((F1, Happy, Sad)));
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, true, |_| panic!("conflict must not write")), Err(Conflict));
    assert_eq!(active.expression_for_key(KeyCode::F1), Some(Happy));
    edit_expression_shortcut(&mut draft, &active, Sad, Some(F2));
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, true, |_| Err("fixture".into())), Err(SaveFailed));
    assert_eq!(draft.as_ref().unwrap().proposed.get(Sad), Some(F2));
    assert_eq!(active.get(Sad), None);
    active.set(Relaxed, Some(F2));
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, true, |_| panic!("stale draft must not write")), Err(Stale));
    assert_eq!(active.expression_for_key(KeyCode::F2), Some(Relaxed));
}

#[test]
fn v0921_cancel_keeps_binding_but_confirmed_unassign_removes_it_from_dispatch() {
    let mut active = ExpressionHotkeys::default();
    let face = FaceExpression::Happy;
    active.set(face, Some(ExpressionHotkey::F1));
    let mut draft = None;
    edit_expression_shortcut(&mut draft, &active, face, None);
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, false, |_| panic!("cancel must not write")), Ok(false));
    assert_eq!(active.expression_for_key(KeyCode::F1), Some(face));

    let dir = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
    let path = dir.audio();
    std::fs::write(&path, br#"{ "fixture_preserved": true }"#).unwrap();
    AppSettings::save_expression_hotkeys_to_path(&path, &active).unwrap();
    assert_eq!(decode_settings(&std::fs::read(&path).unwrap()).unwrap().expression_hotkeys.get(face), Some(ExpressionHotkey::F1));
    edit_expression_shortcut(&mut draft, &active, face, None);
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, true,
        |candidate| AppSettings::save_expression_hotkeys_to_path(&path, candidate)), Ok(true));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["fixture_preserved"], true);
    let reloaded = decode_settings(&bytes).unwrap();
    assert!(draft.is_none());
    assert_eq!(active.expression_for_key(KeyCode::F1), None);
    assert_eq!(reloaded.expression_hotkeys.expression_for_key(KeyCode::F1), None);
}

#[test]
fn v0922_v0923_candidate_namespaces_exclude_stop_and_keep_physical_values() {
    assert!(ExpressionHotkey::ALL.into_iter().all(|key| key.key_code() != RESERVED_AUDIO_KEY));
    assert!(ShowPresetHotkey::ALL.into_iter().all(|key| key.key_code() != RESERVED_AUDIO_KEY));
    assert!(serde_json::from_str::<ExpressionHotkey>(r#""M""#).is_err());
    assert!(serde_json::from_str::<ShowPresetHotkey>(r#""M""#).is_err());
    assert_eq!(serde_json::to_string(&ExpressionHotkey::F1).unwrap(), r#""F1""#);
    assert_eq!(ShowPresetHotkey::Digit2.key_code(), KeyCode::Digit2);
    assert_ne!(ShowPresetHotkey::Digit2.key_code(), KeyCode::Numpad2);
}

#[test]
fn v0924_headless_held_apply_key_writes_candidate_once() {
    let ctx = egui::Context::default();
    let space = |pressed, repeat| egui::Event::Key {
        key: egui::Key::Space, physical_key: None, pressed, repeat, modifiers: egui::Modifiers::NONE,
    };
    let mut active = ExpressionHotkeys::default();
    let mut draft = None;
    edit_expression_shortcut(&mut draft, &active, FaceExpression::Happy, Some(ExpressionHotkey::F1));
    let mut writes = 0;
    let mut activations = 0;
    for (index, events) in [vec![], vec![space(true, false)], vec![space(true, true)], vec![space(false, false)]].into_iter().enumerate() {
        let _ = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let button = expression_shortcut_confirm_button(ui, true, UiLanguage::English);
            if index == 0 { button.request_focus(); }
            if single_button_activation(&button) {
                activations += 1;
                finish_expression_shortcuts(&mut draft, &mut active, true, |_| { writes += 1; Ok(()) }).unwrap();
            }
        });
    }
    assert_eq!(activations, 1);
    assert_eq!(writes, 1);
    assert!(draft.is_none());
}

#[test]
fn v0927_undo_only_last_slot_and_rejects_a_new_conflict() {
    use ExpressionHotkey::*;
    use FaceExpression::*;
    let mut active = ExpressionHotkeys::default();
    active.set(Happy, Some(F1));
    let mut draft = None;
    edit_expression_shortcut(&mut draft, &active, Sad, Some(F3));
    edit_expression_shortcut(&mut draft, &active, Happy, Some(F2));
    let mut undo = draft.as_ref().unwrap().last_change();
    assert_eq!(finish_expression_shortcuts(&mut draft, &mut active, true, |_| Ok(())), Ok(true));
    active.set(Angry, Some(F1));
    assert_eq!(undo_expression_shortcut(&mut undo, &mut active, |_| panic!("conflict must not save")),
        Err(ExpressionShortcutApplyError::Conflict));
    active.set(Angry, Some(F4));
    assert_eq!(undo_expression_shortcut(&mut undo, &mut active, |_| Ok(())), Ok(true));
    assert_eq!((active.get(Happy), active.get(Sad), active.get(Angry)), (Some(F1), Some(F3), Some(F4)));
    assert!(undo.is_none());
}

#[test]
fn v0928_confirm_cancel_and_escape_restore_stable_origin_only_when_closed() {
    let context = egui::Context::default();
    for route in ["confirm", "cancel", "escape"] {
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            let origin = ui.push_id("fixture-origin", |ui| ui.button("Choose expression key")).inner;
            let closing = ui.button(route);
            closing.request_focus();
            restore_expression_shortcut_focus(ui.ctx(), Some(origin.id), false);
            assert!(closing.has_focus());
            restore_expression_shortcut_focus(ui.ctx(), Some(origin.id), true);
            assert!(origin.has_focus());
        });
    }
}

#[test]
fn v0929_unsupported_platform_cannot_report_registered() {
    assert_eq!(background_chord_status(false, false, UiLanguage::Japanese), "macOSのみ対応");
    assert_eq!(background_chord_status(false, true, UiLanguage::English), "Available only on macOS");
}

fn background_chord_status(supported: bool, registered: bool, language: UiLanguage) -> &'static str {
    match (supported, registered) {
        (false, _) => language.text("macOSのみ対応", "Available only on macOS"),
        (true, true) => language.text("この起動中に登録済み", "Registered for this session"),
        (true, false) => language.text("未登録", "Not registered"),
    }
}

pub(super) fn shortcut_reference(ui: &mut egui::Ui, studio: &Studio, settings: &AppSettings, language: UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    #[cfg(target_os = "macos")]
    let registered = studio.global_stop_registered;
    #[cfg(not(target_os = "macos"))]
    let registered = { let _ = studio; false };
    egui::CollapsingHeader::new(tr("キー割当一覧", "Keyboard shortcuts"))
        .id_salt("settings-advanced-keyboard-reference").open(settings_bulk_override(studio, Page::Advanced)).show(ui, |ui| {
        ui.label(format!("{STOP_CHORD}: {} ({})", stop_audio_label(language), tr("アプリが前面", "app focused")));
        ui.label(format!("{STOP_CHORD}: {} ({})", tr("バックグラウンド停止", "Background stop"),
            background_chord_status(cfg!(target_os = "macos"), registered, language)));
        ui.label(format!("Control + Option + M: {}", tr("ミュート切替（入力欄の外）", "Toggle mute (outside text input)")));
        let restart = settings.restart_confirmation_hotkey.filter(|key| !key.conflicts_with_existing_shortcut())
            .map_or_else(|| tr("有効な割当なし", "No valid assignment").into(), |key| format!("Control + Option + {}", key.label()));
        ui.label(format!("{}: {restart}", tr("再起動の確認を開く", "Open restart confirmation")));
        ui.small(tr("表情と配信セットは入力欄がキーを受け取っていないときだけ。", "Expression and show shortcuts apply only when text input does not capture the keys."));
        for key in ExpressionHotkey::ALL {
            let Some(face) = settings.expression_hotkeys.expression_for_key(key.key_code()) else { continue };
            ui.label(format!("{}: {} · {}", key.label(), tr("表情", "Expression"), face.label()));
        }
        for key in ShowPresetHotkey::ALL {
            let Some(preset) = show_preset_for_hotkey(settings, key) else { continue };
            guide_wrapped_text(ui, &format!("Control + Option + {}: {} · {}", key.label(),
                tr("配信セット", "Show preset"), persona_display_name(&preset.name)));
        }
    });
}

#[test]
fn v0917_both_stop_histories_are_english_and_keep_distinct_outcomes() {
    let now = Instant::now();
    let mut state = ChatState::default();
    let mut bgm = BgmState::default();
    state.emergency_speech_stop.observe_request(now);
    bgm.emergency_bgm_stop.observe_request(now);
    bgm.emergency_bgm_stop.observe_result(emergency_stop::WorkerOutcome::ReportedCancellation);
    let check = now + Duration::from_secs(3);
    let en = stop_history_lines(&state, &bgm, check, UiLanguage::English);
    assert_eq!(en[0].as_deref(), Some("Last speech stop: Stop unconfirmed (awaiting response)"));
    assert_eq!(en[1].as_deref(), Some("Last background music stop: Cancellation acknowledged"));
    let ja = stop_history_lines(&state, &bgm, check, UiLanguage::Japanese);
    assert!(ja[0].as_deref().unwrap().contains("停止未確認"));
    assert!(ja[1].as_deref().unwrap().contains("取消応答あり"));
}

#[test]
fn v0918_headless_tab_and_press_edge_activate_stop_once() {
    let context = egui::Context::default();
    let key = |key, pressed, repeat| egui::Event::Key {
        key, physical_key: None, pressed, repeat, modifiers: egui::Modifiers::NONE,
    };
    let mut activations = 0;
    let mut focused = false;
    for events in [
        vec![], vec![key(egui::Key::Tab, true, false)], vec![key(egui::Key::Tab, false, false)],
        vec![key(egui::Key::Space, true, false)], vec![key(egui::Key::Space, true, true)],
        vec![key(egui::Key::Space, false, false)],
    ] {
        let _ = context.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let response = stop_button(ui, UiLanguage::English);
            focused |= response.has_focus();
            activations += usize::from(single_button_activation(&response));
        });
    }
    assert!(focused);
    assert_eq!(activations, 1);
}

#[test]
fn v0919_registration_label_is_not_the_configured_chord() {
    let language = UiLanguage::English;
    assert_eq!(background_chord_status(true, false, language), "Not registered");
    assert_eq!(background_chord_status(true, true, language), "Registered for this session");
    assert_eq!(background_chord_status(false, true, language), "Available only on macOS");
    let settings = AppSettings::default();
    assert!(ExpressionHotkey::ALL.into_iter().all(|key| settings.expression_hotkeys.expression_for_key(key.key_code()).is_none()));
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
    ui.small(settings.ui_language.text(
        "BGMの出力はBGMの設定で選びます。発話先を変えてもBGMとマイクは変わりません。",
        "BGM has its own output setting. Speech routing does not change BGM or microphone input.",
    ));
    device_selectors(ui, settings, state, pending_preset, true);
    ui.small(syphon_label());
    setup_notice(ui, settings, state);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn reconcile_v0008_silent_preview_distinguishes_reselect_from_reconnect_without_echoing_device_id() {
    use audio_output::OutputPreviewFailure;
    use crate::tts_failure::{OUTPUT_FIXED_DEVICE_MISSING, OUTPUT_SAVED_ID_INVALID, OUTPUT_UNAVAILABLE};
    let text = |error, language| speech_output_preview_failure(OutputPreviewFailure::classify(error, true), language);
    assert!(text(OUTPUT_SAVED_ID_INVALID, UiLanguage::Japanese).contains("選び直し"));
    assert!(text(OUTPUT_FIXED_DEVICE_MISSING, UiLanguage::Japanese).contains("再接続"));
    assert!(text(OUTPUT_SAVED_ID_INVALID, UiLanguage::English).contains("Select the device again"));
    assert!(text(OUTPUT_FIXED_DEVICE_MISSING, UiLanguage::English).contains("Reconnect"));
    assert!(!text(OUTPUT_UNAVAILABLE, UiLanguage::English).contains("Reconnect"));
    let private = "/private/fixture-uid";
    assert!(!text(private, UiLanguage::English).contains(private));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn reconcile_v0100_bgm_and_speech_output_names_are_separate() {
    let settings=AppSettings { tts_output_device_id:Some("coreaudio:speech-output".into()),
        bgm_output_device_id:Some("coreaudio:music-output".into()),..Default::default() };
    let mut chat=ChatState::default();
    chat.tts_output_devices=vec![
        AudioOutputDeviceChoice { id:"coreaudio:speech-output".into(),label:"Speech A".into(),wired_fallback:true },
        AudioOutputDeviceChoice { id:"coreaudio:music-output".into(),label:"Music B".into(),wired_fallback:true },
    ];
    let voice=output_label(&settings,&chat);
    let bgm=requested_bgm_output_label(settings.bgm_output_device_id.as_deref(),&chat,UiLanguage::Japanese);
    let line=bgm_receipt_label(&bgm,UiLanguage::Japanese);
    assert_eq!(voice,"Speech A");assert_eq!(bgm,"Music B");
    assert!(line.contains("BGM")&&line.contains("Music B")&&!line.contains("Speech A"));
    let speech=speech_route_summary(audio_output::RouteSource::Fixed,Some(&voice),UiLanguage::Japanese);
    assert!(speech.contains("Speech A")&&!speech.contains("Music B"));
    assert!(!line.contains("coreaudio:")&&!speech.contains("coreaudio:"));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn speech_route_summary_distinguishes_modes_and_fallback_reasons() {
    use audio_output::{FallbackReason, RouteSource};
    let label = Some("USB Audio");
    for (language, expected) in [
        (UiLanguage::Japanese, ["固定先", "自動：システム既定", "残量0%", "利用できない", "機器が切断", "自動選択から除外"]),
        (UiLanguage::English, ["Fixed device", "Automatic: system default", "reported 0%", "output unavailable", "device disconnected", "excluded from automatic selection"]),
    ] {
        let modes = [
            RouteSource::Fixed,
            RouteSource::SystemDefault,
            RouteSource::AutomaticFallback(FallbackReason::BluetoothBatteryEmpty),
            RouteSource::AutomaticFallback(FallbackReason::DefaultUnavailable),
            RouteSource::AutomaticFallback(FallbackReason::BluetoothDisconnected),
            RouteSource::AutomaticFallback(FallbackReason::BuiltinExcluded),
        ];
        let lines = modes.map(|mode| speech_route_summary(mode, label, language));
        for (index, (line, marker)) in lines.iter().zip(expected).enumerate() {
            assert!(line.contains("USB Audio") && line.contains(marker), "{line}");
            assert!(!line.contains(char::from(10)), "{line}");
            assert!(!lines[..index].contains(line), "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use bevy::ecs::system::RunSystemOnce;

    #[cfg(target_os = "macos")]
    #[test]
    fn voice_preview_paid_confirmation_is_single_use_and_bound_to_the_selected_sample() {
        use std::cell::RefCell;
        use tts_test_cache::PreviewLanguage;
        let mut chat = ChatState::default();
        let mut settings = AppSettings { tts_backend: TtsBackend::OpenAi, ..Default::default() };
        let now = Instant::now();
        let launched = RefCell::new(Vec::new());
        let fake = |text: tts_test_cache::SpeechText, _: AppSettings, _, _, _| {
            launched.borrow_mut().push(text.as_str().to_owned());
            let (_tx, receiver) = mpsc::channel();
            SpeechTask { stages: Arc::new(super::speech_stage_timing::Stages::new(Instant::now())), receiver, cancel: Arc::new(AtomicBool::new(false)), pinned_output: Arc::new(Mutex::new(None)) }
        };
        let dispatch = |chat: &mut ChatState, cfg: &AppSettings, action, elapsed| {
            apply_preview_action(chat, cfg, false, false, action, now + Duration::from_secs(elapsed), fake)
        };
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 0), PreviewDecision::Ignored);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::AskOrPlay, 0), PreviewDecision::Armed);
        assert!(launched.borrow().is_empty());
        chat.studio.preview_language = PreviewLanguage::English;
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 0), PreviewDecision::Ignored);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::AskOrPlay, 0), PreviewDecision::Armed);
        settings.openai_tts_mode = OpenAiTtsMode::SpeechApi;
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 1), PreviewDecision::Ignored);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::AskOrPlay, 1), PreviewDecision::Armed);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 21), PreviewDecision::Ignored);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::AskOrPlay, 22), PreviewDecision::Armed);
        chat.audio_muted = true;
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 22), PreviewDecision::Ignored);
        chat.audio_muted = false;
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 22), PreviewDecision::Ignored);
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::AskOrPlay, 22), PreviewDecision::Armed);
        assert!(matches!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 22), PreviewDecision::Started(_)));
        assert_eq!(dispatch(&mut chat, &settings, PreviewAction::Confirm, 22), PreviewDecision::Ignored);
        assert_eq!(launched.borrow().as_slice(), ["This is a short test of the English voice."]);
    }

    #[test]
    fn reconcile_v0127_voice_preview_and_microphone_probe_reject_overlap_in_both_orders() {
        use std::cell::Cell;
        let now = Instant::now();
        let mut chat = ChatState::default();
        let paid = AppSettings { tts_backend: TtsBackend::OpenAi, ..Default::default() };
        let local = AppSettings { tts_backend: TtsBackend::MacOs, ..Default::default() };
        let launches = Cell::new(0);
        let fake = |_: tts_test_cache::SpeechText, _: AppSettings, _, _, _| {
            launches.set(launches.get() + 1);
            let (_tx, receiver) = mpsc::channel();
            SpeechTask { stages: Arc::new(super::speech_stage_timing::Stages::new(Instant::now())), receiver, cancel: Arc::new(AtomicBool::new(false)), pinned_output: Arc::new(Mutex::new(None)) }
        };
        let (tx, rx) = mpsc::channel();
        let start_probe = |_, _| (rx, Arc::new(AtomicBool::new(false)));
        assert_eq!(apply_preview_action(&mut chat, &paid, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Armed);
        assert!(dispatch_microphone_probe(&mut chat, None, false, true, start_probe));
        assert!(!paid_preview_is_armed(&chat, &paid, now));
        for action in [PreviewAction::Confirm, PreviewAction::AskOrPlay] {
            assert_eq!(apply_preview_action(&mut chat, &paid, false, false, action, now, fake), PreviewDecision::Ignored);
        }
        assert_eq!(apply_preview_action(&mut chat, &local, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Ignored);
        chat.microphone_probe_cancel.as_ref().unwrap().store(true, Ordering::Release);
        assert_eq!(apply_preview_action(&mut chat, &local, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Ignored);
        assert_eq!(launches.get(), 0);
        drop(tx);
        chat.microphone_probe_pending = None; // mock terminal release
        chat.microphone_probe_finished_at = Some(now);
        let just_before = now + MICROPHONE_PREVIEW_GUARD - Duration::from_millis(1);
        let boundary = now + MICROPHONE_PREVIEW_GUARD;
        assert_eq!(apply_preview_action(&mut chat, &local, false, false, PreviewAction::AskOrPlay, just_before, fake), PreviewDecision::Ignored);
        assert_eq!(apply_preview_action(&mut chat, &paid, false, false, PreviewAction::Confirm, boundary, fake), PreviewDecision::Ignored);
        assert!(matches!(apply_preview_action(&mut chat, &local, false, false, PreviewAction::AskOrPlay, boundary, fake), PreviewDecision::Started(_)));
        assert!(!dispatch_microphone_probe(&mut chat, None, false, true, |_, _| panic!("test voice already owns audio")));
        assert_eq!(launches.get(), 1);
    }

    #[test]
    fn voice_preview_local_duplicate_inputs_do_not_queue_a_second_worker() {
        use std::cell::Cell;
        let mut chat = ChatState::default();
        let cfg = AppSettings { tts_backend: TtsBackend::Voicevox, ..Default::default() };
        let now = Instant::now();
        let starts = Cell::new(0);
        let fake = |text: tts_test_cache::SpeechText, _: AppSettings, _, _, _| {
            assert!(text.as_str().starts_with("日本語"));
            starts.set(starts.get() + 1);
            let (_tx, receiver) = mpsc::channel();
            SpeechTask { stages: Arc::new(super::speech_stage_timing::Stages::new(Instant::now())), receiver, cancel: Arc::new(AtomicBool::new(false)), pinned_output: Arc::new(Mutex::new(None)) }
        };
        assert!(matches!(apply_preview_action(&mut chat, &cfg, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Started(_)));
        assert_eq!(apply_preview_action(&mut chat, &cfg, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Ignored);
        chat.speech_pending = None; // even an immediate worker result cannot repeat a same-frame click
        assert_eq!(apply_preview_action(&mut chat, &cfg, false, false, PreviewAction::AskOrPlay, now, fake), PreviewDecision::Ignored);
        assert_eq!(apply_preview_action(&mut chat, &cfg, false, true, PreviewAction::AskOrPlay, now + Duration::from_secs(1), fake), PreviewDecision::Ignored);
        assert_eq!(starts.get(), 1);
    }

    #[test]
    fn reconcile_v0048_realtime_status_distinguishes_transport_input_rate_and_presented_output() {
        use audio_output::RealtimeSink;
        let cfg = AppSettings::default();
        let (_tx, rx) = mpsc::channel();
        let mut state = ChatState {
            speech_pending: Some(Mutex::new(rx)),
            speech_cancel: Some(Arc::new(AtomicBool::new(false))),
            speech_route: Some(TtsRoute::OpenAiRealtime),
            ..ChatState::default()
        };
        let ja = UiLanguage::Japanese;
        let unknown = realtime_status_line(&state, ja).unwrap();
        assert!(unknown.contains("音声受信待ち") && unknown.contains("24000 Hz"));
        assert!(unknown.contains("未確認") && !unknown.contains("出力を検出"));
        // Intentionally misleading label: classification must use the
        // resolved transport and format, not text entered into the picker.
        let receipt = Arc::new(Mutex::new(Some(SpeechOutputLabel {
            name: Some("Bluetooth in display name only".into()),
            selected_at: SystemTime::now(),
            policy: SpeechOutputPolicy::capture(&cfg),
            route: audio_output::RouteSource::Fixed,
            realtime_sink: RealtimeSink::for_transport(false, Some(48_000)),
        })));
        state.speech_pinned_output = Some(receipt.clone());
        let wired = realtime_status_line(&state, ja).unwrap();
        assert!(wired.contains("入力 24000 Hz") && wired.contains("出力 48000 Hz"));
        assert!(!wired.contains("Bluetooth") && !wired.contains("出力を検出"));
        receipt.lock().unwrap().as_mut().unwrap().realtime_sink = RealtimeSink::for_transport(true, None);
        let bt = realtime_status_line(&state, ja).unwrap();
        assert!(bt.contains("全音声の受信完了待ち（Bluetooth）") && bt.contains("未確認"));
        assert!(!bt.contains("48000") && !bt.contains("出力を検出"));
        assert_eq!(state.speech_playback_elapsed_ms.load(Ordering::Acquire), 0);
        state.speech_playback_announced = true;
        assert!(realtime_status_line(&state, ja).unwrap().starts_with("アプリ側で出力を検出"));
        state.speech_cancel.as_ref().unwrap().store(true, Ordering::Release);
        assert!(realtime_status_line(&state, ja).unwrap().starts_with("出力を停止中"));
        state.speech_pending = None;
        assert!(realtime_status_line(&state, ja).is_none());
    }

    #[test]
    fn reconcile_v0058_realtime_before_pcm_is_not_playing() {
        let (_tx,rx)=mpsc::channel();
        let mut state=ChatState { speech_pending:Some(Mutex::new(rx)),speech_route:Some(TtsRoute::OpenAiRealtime),..Default::default() };
        assert_eq!(state.speech_playback_elapsed_ms.load(Ordering::Relaxed),0);
        assert!(!state.speech_playback_announced);
        let waiting=realtime_status_line(&state,UiLanguage::English).unwrap();
        assert!(waiting.contains("waiting for audio") && !waiting.contains("detected output"));
        state.speech_playback_announced=true; // only after separate app output event.
        assert!(realtime_status_line(&state,UiLanguage::English).unwrap().contains("App detected output"));
    }

    #[test]
    fn reconcile_v0011_prior_output_receipt_is_not_shown_as_current_after_changing_output() {
        let mut settings = AppSettings {
            tts_output_device_id: Some("device-a".into()),
            ..AppSettings::default()
        };
        let receipt = super::super::SpeechOutputLabel {
            name: Some("Speaker A".into()),
            selected_at: SystemTime::now() - Duration::from_secs(122),
            policy: super::super::SpeechOutputPolicy::capture(&settings),
            #[cfg(target_os = "macos")]
            route: audio_output::RouteSource::Fixed,
            #[cfg(target_os = "macos")]
            realtime_sink: None,
        };
        settings.tts_output_device_id = Some("device-b".into());
        let next = super::super::SpeechOutputPolicy::capture(&settings);
        let active = format_speech_output_receipt(&receipt, true, &next, UiLanguage::Japanese);
        let prior = format_speech_output_receipt(&receipt, false, &next, UiLanguage::Japanese);
        assert!(active.starts_with("今回の発話に固定した出力先"));
        assert!(prior.starts_with("前回の発話で選んだ出力先（変更前の設定）"));
        for line in [active, prior] {
            assert!(line.contains("Speaker A"));
            assert!(line.contains("2分前"));
            assert!(!line.contains("device-a") && !line.contains("device-b"));
        }
        assert!(can_edit_device_selection(false, true, true, false, false));
        assert!(!can_edit_device_selection(true, true, true, false, false));
        assert!(!can_edit_device_selection(false, true, true, true, false));
        assert!(!can_edit_device_selection(false, true, true, false, true));
    }

    #[test]
    fn shareable_build_ids_do_not_export_custom_labels_or_paths() {
        assert_eq!(shareable_build_id("4dc26f1"), "4dc26f1");
        assert_eq!(shareable_build_id("/fixture-private/path"), "unverified");
        assert_eq!(shareable_build_id("custom-user-label"), "unverified");
        assert_eq!(shareable_build_id(""), "unverified");
    }

    #[test]
    fn receipt_stays_with_the_launched_voice_and_never_shares_text_or_devices() {
        let mut settings = AppSettings::default();
        settings.voice = "fixture-voice".to_owned();
        settings.tts_output_device_id = Some("fixture-device".to_owned());
        let mut state = ChatState { status: "fixture-status".into(), draft: "fixture-draft".into(), ..Default::default() };
        state.studio.start_speech(&settings);
        settings.voice = "new-choice".to_owned();
        state.studio.finish_speech(Some(&Ok(())), true);
        assert_ne!(state.studio.last_success, Some(VoiceTarget::capture(&settings)));
        state.studio.start_speech(&settings);
        state.studio.finish_speech(Some(&Err(SpeechFailure::Failed("fixture-provider".to_owned()))), false);
        let summary = shareable_summary(&state, settings.llm_provider);
        assert!(!summary.contains("fixture") && summary.contains("last_tts=macos_say"));
        assert_eq!(state.studio.last.unwrap().outcome, ("合成失敗", "Synthesis failed"));
        settings.tts_output_device_id = None;
        assert_ne!(state.studio.last.unwrap().target, VoiceTarget::capture(&settings));
    }

    #[test]
    fn v0832_v0834_share_uses_provider_category_and_explicit_review() {
        let settings = AppSettings {
            llm_provider: LlmProvider::OpenAiCompatible,
            openai_compatible_url: "fixture-internal.example.invalid".to_owned(),
            model: "fixture-custom-model".to_owned(),
            ..Default::default()
        };
        let mut state = ChatState { openai_compatible_api_key_entry: "fixture-inert-secret".to_owned(), ..Default::default() };
        let preview = shareable_summary(&state, settings.llm_provider);
        assert!(preview.contains("llm_method=openai_compatible"));
        assert!(!preview.contains("fixture-"));
        assert!(finish_share_review(&mut state.studio.share_review, true).is_none());
        state.studio.share_review = Some(preview.clone());
        assert!(finish_share_review(&mut state.studio.share_review, false).is_none());
        assert!(state.studio.share_review.is_none());
        state.studio.share_review = Some(preview.clone());
        let now = shareable_summary(&state, LlmProvider::Ollama);
        assert_ne!(preview, now);
        assert_eq!(finish_share_review(&mut state.studio.share_review, true).as_deref(), Some(preview.as_str()));
        assert!(finish_share_review(&mut state.studio.share_review, true).is_none());
    }

    #[test]
    fn output_unobserved_does_not_confirm_a_ready_or_audible_voice() {
        let settings = AppSettings::default();
        let mut studio = Studio::default();
        studio.start_speech(&settings);
        studio.finish_speech(Some(&Ok(())), false);
        assert!(studio.last_success.is_none());
        assert_eq!(studio.last.unwrap().category, "output_unobserved");
        assert_eq!(studio.last.unwrap().outcome, ("処理応答あり・音声出力の確認なし", "Worker replied; audio output unverified"));
    }

    #[test]
    fn resume_gap_requires_thirty_seconds_or_clock_rollback() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert!(!observation_gap(None, now));
        assert!(!observation_gap(Some(now), now + Duration::from_secs(29)));
        assert!(observation_gap(Some(now), now + Duration::from_secs(30)));
        assert!(observation_gap(Some(now), now - Duration::from_secs(1)));
    }

    #[test]
    fn idle_gap_invalidates_availability_without_reopening_or_losing_device_choice() {
        let saved = "coreaudio:saved:output";
        let settings = AppSettings { tts_backend: TtsBackend::MlxAudio, tts_output_device_id: Some(saved.into()), ..Default::default() };
        let mut state = ChatState::default();
        let now = SystemTime::now();
        state.tts_probe = Some(TtsProbeRecord::for_settings(&settings, TtsProbeState::ModelMissing));
        assert!(probe_label(&settings, &state).contains("確認できず"));
        state.tts_output_devices.push(AudioOutputDeviceChoice {
            id: saved.into(),
            label: "sample".into(),
            #[cfg(target_os = "macos")]
            wired_fallback: false,
        });
        assert_eq!(output_label(&settings, &state), "sample");
        let (input_sender, input_receiver) = mpsc::channel();
        let (output_sender, output_receiver) = mpsc::channel();
        input_sender.send(Err("fixture-old-input".into())).unwrap();
        output_sender.send(Err("fixture-old-output".into())).unwrap();
        state.microphone_devices_pending = Some(Mutex::new(input_receiver));
        state.tts_output_devices_pending = Some(Mutex::new(output_receiver));
        let (style_sender, style_receiver) = mpsc::channel();
        style_sender.send(Err("stale styles".into())).unwrap();
        state.voicevox_styles_pending = Some(Mutex::new(style_receiver));
        state.voicevox_styles_endpoint_fingerprint = Some(9);
        state.ollama_models_base_url = Some("fixture-only".into());
        state.ollama_available_models.push("fixture-model".into());
        let (_, active_reply) = mpsc::channel();
        state.pending = Some(Mutex::new(active_reply));
        check_interruption(&mut state, now);
        check_interruption(&mut state, now + Duration::from_secs(35));
        monitor_microphone_device_enumeration(&mut state);
        monitor_tts_output_device_enumeration(&mut state);
        assert!(state.microphone_devices_error.is_none() && state.tts_output_devices_error.is_none());
        assert!(state.studio.resume_notice && state.studio.camera_inventory_stale);
        assert!(state.ollama_models_base_url.is_none() && state.ollama_available_models.is_empty());
        assert!(state.voicevox_styles_pending.is_none() && state.voicevox_styles_endpoint_fingerprint.is_none());
        assert!(state.pending.is_some(), "a check gap must not cancel an active reply");
        assert!(state.tts_probe.is_none() && state.tts_output_devices.is_empty());
        assert!(state.tts_output_devices_pending.is_none() && state.microphone_devices_pending.is_none());
        assert!(output_label(&settings, &state).contains("未確認"));
        assert!(state.speech_pending.is_none());
    }

    #[test]
    fn queued_speech_completion_cannot_restore_evidence_after_resume() {
        let settings = AppSettings::default();
        let mut state = ChatState::default();
        let now = SystemTime::now();
        check_interruption(&mut state, now);
        state.studio.start_speech(&settings);
        state.studio.finish_speech(Some(&Ok(())), true);
        assert!(state.studio.last.is_some());
        assert!(state.studio.last_success.is_some());

        state.studio.start_speech(&settings);
        let (_, live_speech) = mpsc::channel();
        state.speech_pending = Some(Mutex::new(live_speech));
        let live_cancel = Arc::new(AtomicBool::new(false));
        state.speech_cancel = Some(live_cancel.clone());
        check_interruption(&mut state, now + Duration::from_secs(30));
        state.studio.finish_speech(Some(&Ok(())), true);
        assert!(state.studio.last.is_none());
        assert!(state.studio.last_success.is_none());
        assert!(state.studio.success_at.is_none());
        assert!(state.speech_pending.is_some());
        assert!(!live_cancel.load(Ordering::Acquire));

        state.studio.start_speech(&settings);
        state.studio.finish_speech(Some(&Ok(())), true);
        assert_eq!(state.studio.last.unwrap().category, "completed");
        assert!(state.studio.last_success.is_some());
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

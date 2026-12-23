//! Deterministic, provider-free conversation replay for the AIVTuber harness.
//!
//! This harness exercises the same avatar-state priority resolver used by the
//! application. Fixture timestamps are virtual time; they are not provider or
//! device latency measurements.

use super::{
    AppEvent, AvatarMotionState, BgmState, ChatState, SpeechFailure, TtsBackend,
    audio_muted_blocks_output, audio_stop_requests, monitor_speech, poll_bgm_playback,
    resolve_avatar_motion_state, status_is_error,
};
use bevy::prelude::{App, IntoScheduleConfigs, MessageReader, ResMut, Resource, Update};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

const FIXTURE_SAFE_TTS_FAILURE_STATUS: &str =
    "読み上げに失敗しました。音声設定を確認してから、必要なら手動で音声テストを行ってください。";

/// Deterministic linearly interpolated percentile for bounded runtime samples.
/// Returns `None` for invalid input rather than hiding telemetry corruption.
pub(crate) fn percentile(values: &mut [f32], quantile: f32) -> Option<f32> {
    if values.is_empty()
        || !quantile.is_finite()
        || !(0.0..=1.0).contains(&quantile)
        || values.iter().any(|value| !value.is_finite())
    {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let position = quantile * (values.len() - 1) as f32;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let fraction = position - lower as f32;
    Some(values[lower] + (values[upper] - values[lower]) * fraction)
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum MockAction {
    SttStarted,
    SttCompleted,
    LlmCompleted,
    TtsPlaybackStarted,
    TtsCompleted,
    LlmFailed,
    SttTimedOut,
    TtsInterrupted,
    LlmStarted,
    AudioMuted,
    AudioUnmuted,
    BgmStarted,
}

impl MockAction {
    fn label(self) -> &'static str {
        match self {
            Self::SttStarted => "stt_started",
            Self::SttCompleted => "stt_completed",
            Self::LlmCompleted => "llm_completed",
            Self::TtsPlaybackStarted => "tts_playback_started",
            Self::TtsCompleted => "tts_completed",
            Self::LlmFailed => "llm_failed",
            Self::SttTimedOut => "stt_timed_out",
            Self::TtsInterrupted => "tts_interrupted",
            Self::LlmStarted => "llm_started",
            Self::AudioMuted => "audio_muted",
            Self::AudioUnmuted => "audio_unmuted",
            Self::BgmStarted => "bgm_started",
        }
    }
}

#[derive(Clone, Copy)]
struct FixtureEvent {
    at_ms: u64,
    action: MockAction,
    expected: AvatarMotionState,
}

struct FixtureScenario {
    id: &'static str,
    events: &'static [FixtureEvent],
    expected_stage_metrics: &'static [ExpectedStageMetric],
}

#[derive(Resource)]
struct ReplayState {
    now_ms: u64,
    scenario: FixtureScenario,
    cursor: usize,
    stt_pending: bool,
    llm_pending: bool,
    speech_pending: bool,
    speech_playback_active: bool,
    points: Vec<ReplayPoint>,
    stage_metrics: Vec<StageMetric>,
    stt_started_at_ms: Option<u64>,
    llm_started_at_ms: Option<u64>,
    tts_started_at_ms: Option<u64>,
    audio_muted: bool,
    suppressed_speech_count: usize,
    bgm_playback_active: bool,
    tts_stop_requested: bool,
    bgm_stop_requested: bool,
}

#[derive(Clone, Serialize)]
struct ReplayPoint {
    fixture_elapsed_ms: u64,
    event: &'static str,
    expected_state: &'static str,
    actual_state: &'static str,
    passed: bool,
}

#[derive(Serialize)]
struct ScenarioReport {
    id: &'static str,
    passed: bool,
    points: Vec<ReplayPoint>,
    stage_metrics: Vec<StageMetric>,
    audio_muted_final: bool,
    speech_pending_final: bool,
    suppressed_speech_count: usize,
    tts_stop_requested: bool,
    bgm_stop_requested: bool,
}

#[derive(Clone, Serialize)]
struct StageMetric {
    stage: &'static str,
    outcome: &'static str,
    fixture_elapsed_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ExpectedStageMetric {
    stage: &'static str,
    outcome: &'static str,
    fixture_elapsed_ms: u64,
}

#[derive(Serialize)]
pub(crate) struct HarnessReport {
    schema_version: u32,
    mode: &'static str,
    latency_basis: &'static str,
    uses_real_provider: bool,
    plays_audio: bool,
    measures_wall_clock_latency: bool,
    pub(crate) passed: bool,
    scenarios: Vec<ScenarioReport>,
    production_tts_observer: Vec<ProductionTtsCheck>,
    production_bgm_stop_observer: ProductionBgmStopCheck,
    tts_error_display_checks: Vec<TtsErrorDisplayCheck>,
}

#[derive(Serialize)]
struct ProductionTtsCheck {
    scenario: &'static str,
    terminal_state: &'static str,
    pending_cleared: bool,
    backend_cleared: bool,
    cancellation_cleared: bool,
    mouth_reset: bool,
    latency_recorded: bool,
    cancel_reason_recorded: Option<bool>,
    cancel_result_observed_latency_recorded: Option<bool>,
    passed: bool,
}

#[derive(Serialize)]
struct ProductionBgmStopCheck {
    stop_result_observed: bool,
    stop_reason_recorded: bool,
    stop_result_observed_latency_recorded: bool,
    passed: bool,
}

#[derive(Resource, Default)]
struct AppEventCapture(Vec<AppEvent>);

#[derive(Serialize)]
struct TtsErrorDisplayCheck {
    scenario: &'static str,
    expected_error: bool,
    classified_as_error: bool,
    passed: bool,
}

const HAPPY_PATH: &[FixtureEvent] = &[
    FixtureEvent {
        at_ms: 0,
        action: MockAction::SttStarted,
        expected: AvatarMotionState::Listening,
    },
    FixtureEvent {
        at_ms: 500,
        action: MockAction::SttCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 1_300,
        action: MockAction::LlmCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 1_550,
        action: MockAction::TtsPlaybackStarted,
        expected: AvatarMotionState::Talking,
    },
    FixtureEvent {
        at_ms: 2_700,
        action: MockAction::TtsCompleted,
        expected: AvatarMotionState::Idle,
    },
];

const LLM_FAILURE: &[FixtureEvent] = &[
    FixtureEvent {
        at_ms: 0,
        action: MockAction::SttStarted,
        expected: AvatarMotionState::Listening,
    },
    FixtureEvent {
        at_ms: 350,
        action: MockAction::SttCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 900,
        action: MockAction::LlmFailed,
        expected: AvatarMotionState::Idle,
    },
];

const STT_TIMEOUT: &[FixtureEvent] = &[
    FixtureEvent {
        at_ms: 0,
        action: MockAction::SttStarted,
        expected: AvatarMotionState::Listening,
    },
    FixtureEvent {
        at_ms: 1_500,
        action: MockAction::SttTimedOut,
        expected: AvatarMotionState::Idle,
    },
];

const TTS_INTERRUPT: &[FixtureEvent] = &[
    FixtureEvent {
        at_ms: 0,
        action: MockAction::SttStarted,
        expected: AvatarMotionState::Listening,
    },
    FixtureEvent {
        at_ms: 400,
        action: MockAction::SttCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 1_000,
        action: MockAction::LlmCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 1_100,
        action: MockAction::TtsPlaybackStarted,
        expected: AvatarMotionState::Talking,
    },
    FixtureEvent {
        at_ms: 1_250,
        action: MockAction::TtsInterrupted,
        expected: AvatarMotionState::Idle,
    },
];

const HAPPY_PATH_METRICS: &[ExpectedStageMetric] = &[
    ExpectedStageMetric {
        stage: "stt",
        outcome: "success",
        fixture_elapsed_ms: 500,
    },
    ExpectedStageMetric {
        stage: "llm",
        outcome: "success",
        fixture_elapsed_ms: 800,
    },
    ExpectedStageMetric {
        stage: "tts",
        outcome: "success",
        fixture_elapsed_ms: 1_400,
    },
];
const LLM_FAILURE_METRICS: &[ExpectedStageMetric] = &[
    ExpectedStageMetric {
        stage: "stt",
        outcome: "success",
        fixture_elapsed_ms: 350,
    },
    ExpectedStageMetric {
        stage: "llm",
        outcome: "error",
        fixture_elapsed_ms: 550,
    },
];
const STT_TIMEOUT_METRICS: &[ExpectedStageMetric] = &[ExpectedStageMetric {
    stage: "stt",
    outcome: "timeout",
    fixture_elapsed_ms: 1_500,
}];
const TTS_INTERRUPT_METRICS: &[ExpectedStageMetric] = &[
    ExpectedStageMetric {
        stage: "stt",
        outcome: "success",
        fixture_elapsed_ms: 400,
    },
    ExpectedStageMetric {
        stage: "llm",
        outcome: "success",
        fixture_elapsed_ms: 600,
    },
    ExpectedStageMetric {
        stage: "tts",
        outcome: "interrupted",
        fixture_elapsed_ms: 250,
    },
];

const MUTED_LLM_RESPONSE: &[FixtureEvent] = &[
    FixtureEvent {
        at_ms: 0,
        action: MockAction::LlmStarted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 100,
        action: MockAction::LlmCompleted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 200,
        action: MockAction::TtsPlaybackStarted,
        expected: AvatarMotionState::Talking,
    },
    FixtureEvent {
        at_ms: 220,
        action: MockAction::BgmStarted,
        expected: AvatarMotionState::Talking,
    },
    FixtureEvent {
        at_ms: 300,
        action: MockAction::AudioMuted,
        expected: AvatarMotionState::Idle,
    },
    FixtureEvent {
        at_ms: 400,
        action: MockAction::AudioUnmuted,
        expected: AvatarMotionState::Idle,
    },
    FixtureEvent {
        at_ms: 500,
        action: MockAction::LlmStarted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 550,
        action: MockAction::AudioMuted,
        expected: AvatarMotionState::Thinking,
    },
    FixtureEvent {
        at_ms: 600,
        action: MockAction::LlmCompleted,
        expected: AvatarMotionState::Idle,
    },
    FixtureEvent {
        at_ms: 700,
        action: MockAction::AudioUnmuted,
        expected: AvatarMotionState::Idle,
    },
];

const MUTED_LLM_RESPONSE_METRICS: &[ExpectedStageMetric] = &[
    ExpectedStageMetric {
        stage: "llm",
        outcome: "success",
        fixture_elapsed_ms: 100,
    },
    ExpectedStageMetric {
        stage: "tts",
        outcome: "interrupted",
        fixture_elapsed_ms: 200,
    },
    ExpectedStageMetric {
        stage: "llm",
        outcome: "success",
        fixture_elapsed_ms: 100,
    },
];

const SCENARIOS: [FixtureScenario; 5] = [
    FixtureScenario {
        id: "happy_path",
        events: HAPPY_PATH,
        expected_stage_metrics: HAPPY_PATH_METRICS,
    },
    FixtureScenario {
        id: "llm_failure_returns_idle",
        events: LLM_FAILURE,
        expected_stage_metrics: LLM_FAILURE_METRICS,
    },
    FixtureScenario {
        id: "stt_timeout_returns_idle",
        events: STT_TIMEOUT,
        expected_stage_metrics: STT_TIMEOUT_METRICS,
    },
    FixtureScenario {
        id: "tts_interruption_returns_idle",
        events: TTS_INTERRUPT,
        expected_stage_metrics: TTS_INTERRUPT_METRICS,
    },
    FixtureScenario {
        id: "muted_llm_reply_is_not_spoken_or_resumed",
        events: MUTED_LLM_RESPONSE,
        expected_stage_metrics: MUTED_LLM_RESPONSE_METRICS,
    },
];

pub(crate) fn run_mock_conversation_replay() -> HarnessReport {
    let scenarios = SCENARIOS.iter().map(run_scenario).collect::<Vec<_>>();
    let production_tts_observer = run_production_tts_checks();
    let production_bgm_stop_observer = run_production_bgm_stop_check();
    let tts_error_display_checks = run_tts_error_display_checks();
    let passed = scenarios.iter().all(|scenario| scenario.passed)
        && production_tts_observer.iter().all(|check| check.passed)
        && production_bgm_stop_observer.passed
        && tts_error_display_checks.iter().all(|check| check.passed);
    HarnessReport {
        schema_version: 7,
        mode: "headless_mock_conversation_replay",
        latency_basis: "virtual_fixture_clock",
        uses_real_provider: false,
        plays_audio: false,
        measures_wall_clock_latency: false,
        passed,
        scenarios,
        production_tts_observer,
        production_bgm_stop_observer,
        tts_error_display_checks,
    }
}

/// Check source-level UI severity classification using fixed, non-user text.
/// This does not claim that a GUI actually rendered the color.
fn run_tts_error_display_checks() -> Vec<TtsErrorDisplayCheck> {
    let cases = [
        (
            "missing_default_output_device",
            "既定の音声出力デバイスがありません。macOSの「システム設定 > サウンド > 出力」で出力先を接続・選択してください。",
            true,
        ),
        (
            "disconnected_selected_output_device",
            "音声出力: 選択した機器が接続されていません。設定から機器を再選択してください。",
            true,
        ),
        ("tts_synthesis_failure", "TTS合成に失敗しました。", true),
        ("cancelled_speech", "読み上げを中止しました。", false),
        ("completed_speech", "読み上げ完了。", false),
    ];

    cases
        .into_iter()
        .map(|(scenario, status, expected_error)| {
            let classified_as_error = status_is_error(status);
            TtsErrorDisplayCheck {
                scenario,
                expected_error,
                classified_as_error,
                passed: classified_as_error == expected_error,
            }
        })
        .collect()
}

/// Exercise the real application TTS completion observer with synthetic
/// channel results. This does not synthesize or play audio.
fn run_production_tts_checks() -> Vec<ProductionTtsCheck> {
    let cases = [
        ("completed", Some(Ok(())), false),
        (
            "failed",
            Some(Err(SpeechFailure::Failed("fixture synthesis failure".to_owned()))),
            false,
        ),
        (
            "cancelled",
            Some(Err(SpeechFailure::Cancelled(None))),
            true,
        ),
        ("worker_disconnected", None, false),
    ];

    cases
        .into_iter()
        .map(|(scenario, result, is_cancelled)| {
            let (sender, receiver) = mpsc::channel();
            if let Some(result) = result {
                let _ = sender.send(result);
            }
            drop(sender);
            let cancellation = Arc::new(AtomicBool::new(is_cancelled));
            let amplitude = Arc::new(AtomicU32::new(0.75_f32.to_bits()));
            let vowel = Arc::new(AtomicU32::new(2));

            let mut app = App::new();
            app.add_message::<AppEvent>()
                .insert_resource(ChatState {
                    speech_pending: Some(Mutex::new(receiver)),
                    speech_cancel: Some(cancellation.clone()),
                    speech_cancel_requested_at: is_cancelled.then(Instant::now),
                    speech_cancel_reason: is_cancelled.then_some("mute"),
                    speech_backend: Some(TtsBackend::MacOs),
                    speech_text_characters: Some(5),
                    speech_amplitude: amplitude.clone(),
                    speech_vowel: vowel.clone(),
                    // Simulate the callback clock, not audible playback.
                    speech_playback_elapsed_ms: Arc::new(AtomicU32::new(
                        if scenario == "completed" { 1 } else { 0 },
                    )),
                    speech_started_at: Some(Instant::now()),
                    ..ChatState::default()
                })
                .insert_resource(AppEventCapture::default())
                .add_systems(Update, (monitor_speech, capture_app_events).chain());
            app.update();

            let state = app.world().resource::<ChatState>();
            let captured_events = &app.world().resource::<AppEventCapture>().0;
            let pending_cleared = state.speech_pending.is_none();
            let backend_cleared = state.speech_backend.is_none();
            let cancellation_cleared = state.speech_cancel.is_none();
            let mouth_reset = amplitude.load(Ordering::Relaxed) == 0.0_f32.to_bits()
                && vowel.load(Ordering::Relaxed) == 5;
            let latency_recorded = state.last_speech_latency_ms.is_some();
            let cancellation_event = captured_events
                .iter()
                .find(|event| event.event == "speech_cancelled");
            let cancel_reason_recorded = (scenario == "cancelled").then(|| {
                cancellation_event
                    .and_then(|event| event.details.get("cancel_reason"))
                    .and_then(serde_json::Value::as_str)
                    == Some("mute")
            });
            let cancel_result_observed_latency_recorded = (scenario == "cancelled").then(|| {
                cancellation_event
                    .and_then(|event| event.details.get("cancel_request_to_result_observed_ms"))
                    .and_then(serde_json::Value::as_u64)
                    .is_some()
            });
            let cancellation_telemetry_matches = scenario != "cancelled"
                || (cancel_reason_recorded == Some(true)
                    && cancel_result_observed_latency_recorded == Some(true));
            let terminal_state = match scenario {
                "completed" if state.status == crate::tts_failure::SPEECH_CALLBACK_ENDED => {
                    "completed"
                }
                "failed" if state.status == FIXTURE_SAFE_TTS_FAILURE_STATUS => "failed",
                "cancelled" if state.status == "読み上げを中止しました。" => {
                    "cancelled"
                }
                "worker_disconnected" if state.status == "音声合成処理が予期せず終了しました。" => {
                    "worker_disconnected"
                }
                _ => "unexpected",
            };
            let passed = terminal_state == scenario
                && pending_cleared
                && backend_cleared
                && cancellation_cleared
                && mouth_reset
                && latency_recorded
                && cancellation_telemetry_matches;
            ProductionTtsCheck {
                scenario,
                terminal_state,
                pending_cleared,
                backend_cleared,
                cancellation_cleared,
                mouth_reset,
                latency_recorded,
                cancel_reason_recorded,
                cancel_result_observed_latency_recorded,
                passed,
            }
        })
        .collect()
}

fn run_production_bgm_stop_check() -> ProductionBgmStopCheck {
    let (sender, receiver) = mpsc::channel();
    let _ = sender.send(crate::bgm_route::WorkerResult::Ended(crate::bgm_route::End::ReleasedAfterStop));
    drop(sender);
    let mut bgm_state = BgmState::default();
    bgm_state.stop = Some(Arc::new(AtomicBool::new(true)));
    bgm_state.stop_requested_at = Some(Instant::now());
    bgm_state.stop_reason = Some("user");
    bgm_state.result = Some(Mutex::new(receiver));
    let mut app = App::new();
    app.add_message::<AppEvent>()
        .insert_resource(bgm_state)
        .insert_resource(ChatState::default())
        .insert_resource(AppEventCapture::default())
        .add_systems(Update, (poll_bgm_playback, capture_app_events).chain());
    app.update();

    let bgm = app.world().resource::<BgmState>();
    let event = app
        .world()
        .resource::<AppEventCapture>()
        .0
        .iter()
        .find(|event| event.event == "bgm_stopped");
    let stop_result_observed = bgm.stop.is_none() && bgm.result.is_none();
    let stop_reason_recorded = event
        .and_then(|event| event.details.get("stop_reason"))
        .and_then(serde_json::Value::as_str)
        == Some("user");
    let stop_result_observed_latency_recorded = event
        .and_then(|event| event.details.get("stop_request_to_result_observed_ms"))
        .and_then(serde_json::Value::as_u64)
        .is_some();
    let passed =
        stop_result_observed && stop_reason_recorded && stop_result_observed_latency_recorded;
    ProductionBgmStopCheck {
        stop_result_observed,
        stop_reason_recorded,
        stop_result_observed_latency_recorded,
        passed,
    }
}

fn capture_app_events(mut reader: MessageReader<AppEvent>, mut capture: ResMut<AppEventCapture>) {
    capture.0.extend(reader.read().cloned());
}

fn run_scenario(scenario: &FixtureScenario) -> ScenarioReport {
    let mut app = App::new();
    app.insert_resource(ReplayState {
        now_ms: 0,
        scenario: FixtureScenario {
            id: scenario.id,
            events: scenario.events,
            expected_stage_metrics: scenario.expected_stage_metrics,
        },
        cursor: 0,
        stt_pending: false,
        llm_pending: false,
        speech_pending: false,
        speech_playback_active: false,
        points: Vec::with_capacity(scenario.events.len()),
        stage_metrics: Vec::new(),
        stt_started_at_ms: None,
        llm_started_at_ms: None,
        tts_started_at_ms: None,
        audio_muted: false,
        suppressed_speech_count: 0,
        bgm_playback_active: false,
        tts_stop_requested: false,
        bgm_stop_requested: false,
    });
    app.add_systems(Update, advance_replay);

    for event in scenario.events {
        app.world_mut().resource_mut::<ReplayState>().now_ms = event.at_ms;
        app.update();
    }

    let replay = app.world().resource::<ReplayState>();
    let stage_metrics_match = replay.stage_metrics.len() == scenario.expected_stage_metrics.len()
        && replay
            .stage_metrics
            .iter()
            .zip(scenario.expected_stage_metrics)
            .all(|(actual, expected)| {
                actual.stage == expected.stage
                    && actual.outcome == expected.outcome
                    && actual.fixture_elapsed_ms == expected.fixture_elapsed_ms
            });
    let mute_policy_match = scenario.id != "muted_llm_reply_is_not_spoken_or_resumed"
        || (!replay.audio_muted
            && !replay.speech_pending
            && !replay.speech_playback_active
            && !replay.bgm_playback_active
            && replay.suppressed_speech_count == 1
            && replay.tts_stop_requested
            && replay.bgm_stop_requested);
    let passed = replay.cursor == scenario.events.len()
        && replay.points.iter().all(|point| point.passed)
        && stage_metrics_match
        && mute_policy_match;
    ScenarioReport {
        id: replay.scenario.id,
        passed,
        points: replay.points.clone(),
        stage_metrics: replay.stage_metrics.clone(),
        audio_muted_final: replay.audio_muted,
        speech_pending_final: replay.speech_pending,
        suppressed_speech_count: replay.suppressed_speech_count,
        tts_stop_requested: replay.tts_stop_requested,
        bgm_stop_requested: replay.bgm_stop_requested,
    }
}

fn advance_replay(mut replay: ResMut<ReplayState>) {
    while let Some(event) = replay.scenario.events.get(replay.cursor).copied() {
        if event.at_ms > replay.now_ms {
            break;
        }
        match event.action {
            MockAction::SttStarted => {
                replay.stt_pending = true;
                replay.stt_started_at_ms = Some(event.at_ms);
            }
            MockAction::SttCompleted => {
                replay.stt_pending = false;
                replay.llm_pending = true;
                if let Some(metric) =
                    take_stage_metric(&mut replay.stt_started_at_ms, event.at_ms, "stt", "success")
                {
                    replay.stage_metrics.push(metric);
                }
                replay.llm_started_at_ms = Some(event.at_ms);
            }
            MockAction::LlmCompleted => {
                replay.llm_pending = false;
                replay.speech_playback_active = false;
                if audio_muted_blocks_output(replay.audio_muted) {
                    replay.speech_pending = false;
                    replay.suppressed_speech_count += 1;
                    replay.tts_started_at_ms = None;
                } else {
                    replay.speech_pending = true;
                    replay.tts_started_at_ms = Some(event.at_ms);
                }
                if let Some(metric) =
                    take_stage_metric(&mut replay.llm_started_at_ms, event.at_ms, "llm", "success")
                {
                    replay.stage_metrics.push(metric);
                }
            }
            MockAction::LlmStarted => {
                replay.llm_pending = true;
                replay.llm_started_at_ms = Some(event.at_ms);
            }
            MockAction::AudioMuted => {
                let (stop_tts, stop_bgm) = audio_stop_requests(
                    true,
                    replay.speech_pending || replay.speech_playback_active,
                    replay.bgm_playback_active,
                );
                if stop_tts {
                    if let Some(metric) = take_stage_metric(
                        &mut replay.tts_started_at_ms,
                        event.at_ms,
                        "tts",
                        "interrupted",
                    ) {
                        replay.stage_metrics.push(metric);
                    }
                    replay.speech_pending = false;
                    replay.speech_playback_active = false;
                    replay.tts_stop_requested = true;
                }
                if stop_bgm {
                    replay.bgm_playback_active = false;
                    replay.bgm_stop_requested = true;
                }
                replay.audio_muted = true;
            }
            MockAction::AudioUnmuted => replay.audio_muted = false,
            MockAction::TtsPlaybackStarted => {
                replay.speech_playback_active = true;
            }
            MockAction::BgmStarted => replay.bgm_playback_active = true,
            MockAction::LlmFailed => {
                if let Some(metric) =
                    take_stage_metric(&mut replay.llm_started_at_ms, event.at_ms, "llm", "error")
                {
                    replay.stage_metrics.push(metric);
                }
                replay.stt_pending = false;
                replay.llm_pending = false;
                replay.speech_pending = false;
                replay.speech_playback_active = false;
            }
            MockAction::SttTimedOut => {
                if let Some(metric) =
                    take_stage_metric(&mut replay.stt_started_at_ms, event.at_ms, "stt", "timeout")
                {
                    replay.stage_metrics.push(metric);
                }
                replay.stt_pending = false;
                replay.llm_pending = false;
                replay.speech_pending = false;
                replay.speech_playback_active = false;
            }
            MockAction::TtsCompleted | MockAction::TtsInterrupted => {
                let outcome = if matches!(event.action, MockAction::TtsCompleted) {
                    "success"
                } else {
                    "interrupted"
                };
                if let Some(metric) =
                    take_stage_metric(&mut replay.tts_started_at_ms, event.at_ms, "tts", outcome)
                {
                    replay.stage_metrics.push(metric);
                }
                replay.stt_pending = false;
                replay.llm_pending = false;
                replay.speech_pending = false;
                replay.speech_playback_active = false;
            }
        }
        let actual = resolve_avatar_motion_state(
            false,
            replay.speech_pending,
            replay.speech_playback_active,
            replay.llm_pending,
            replay.stt_pending,
            None,
        );
        replay.points.push(ReplayPoint {
            fixture_elapsed_ms: event.at_ms,
            event: event.action.label(),
            expected_state: event.expected.label(),
            actual_state: actual.label(),
            passed: actual == event.expected,
        });
        replay.cursor += 1;
    }
}

fn take_stage_metric(
    started_at_ms: &mut Option<u64>,
    finished_at_ms: u64,
    stage: &'static str,
    outcome: &'static str,
) -> Option<StageMetric> {
    started_at_ms.take().map(|started_at_ms| StageMetric {
        stage,
        outcome,
        fixture_elapsed_ms: finished_at_ms.saturating_sub(started_at_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar_motion::avatar_animation_active;
    use crate::{
        AppEvent, AppSettings, AvatarExpression, AvatarState, ChatMessage, ChatState,
        DirectoryInventory, GuardFailure, GuardedReply, JapaneseGuardStatus,
        MAX_MICROPHONE_CAPTURE_BYTES, MAX_SPRING_DIAGNOSTIC_SAMPLES, ResourceSafetySnapshot,
        ResourceSafetyState, SpeechTask, SpeechTaskLauncher, SpringDeltaSample, StudioTelemetry,
        TtsBackend, avatar_animation_reason, frame_pacing_status, heartbeat_pulse_weight,
        idle_blink_weight, max_microphone_capture_samples, monitor_speech, push_input_samples,
        receive_replies, runtime_debug_snapshot, should_request_background_activity,
        trim_spring_diagnostic_samples, update_idle_breathing,
        write_resource_incident_report_in_directory,
    };
    #[cfg(target_os = "macos")]
    use crate::{obs_captions::ObsCaptions, audio_output, can_start_voice_diagnostic, can_submit_draft, request_speech_cancel, tts_failure};
    #[cfg(target_os = "macos")]
    use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
    use bevy::prelude::{
        ChildOf, GlobalTransform, IntoScheduleConfigs, MinimalPlugins, Time, Transform,
    };
    use bevy::time::TimeUpdateStrategy;
    use bevy_vrm1::prelude::{RestTransform, VrmBone, VrmPath};
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    #[test]
    fn percentile_is_interpolated_and_rejects_invalid_samples() {
        let mut samples = [40.0, 10.0, 30.0, 20.0];
        assert_eq!(percentile(&mut samples, 0.0), Some(10.0));
        assert_eq!(percentile(&mut samples, 0.5), Some(25.0));
        assert_eq!(percentile(&mut samples, 1.0), Some(40.0));
        assert_eq!(percentile(&mut [], 0.95), None);
        assert_eq!(percentile(&mut [1.0], f32::NAN), None);
        assert_eq!(percentile(&mut [1.0, f32::INFINITY], 0.95), None);
    }

    #[test]
    fn spring_diagnostic_history_has_time_and_count_bounds() {
        let mut history = VecDeque::new();
        for index in 0..(MAX_SPRING_DIAGNOSTIC_SAMPLES + 100) {
            history.push_back(SpringDeltaSample {
                elapsed_seconds: index as f64 / 1_000.0,
                delta_degrees: index as f32,
                ..Default::default()
            });
        }
        trim_spring_diagnostic_samples(&mut history, 1.2);
        assert_eq!(history.len(), MAX_SPRING_DIAGNOSTIC_SAMPLES);
        assert_eq!(history.front().unwrap().delta_degrees, 100.0);

        history.push_back(SpringDeltaSample {
            elapsed_seconds: 8.0,
            delta_degrees: 7.0,
            ..Default::default()
        });
        trim_spring_diagnostic_samples(&mut history, 8.1);
        assert_eq!(history.len(), 1);
        assert_eq!(history.front().unwrap().delta_degrees, 7.0);
    }

    #[test]
    fn microphone_capture_buffer_enforces_byte_cap_and_stops_appending() {
        let samples = Arc::new(Mutex::new(Vec::new()));
        let exceeded = AtomicBool::new(false);
        let now = std::time::Instant::now();
        push_input_samples(&[0.25_f32, -0.25], &samples, usize::MAX, 3, &exceeded, Some(now + Duration::from_secs(1)), || now);
        assert_eq!(samples.lock().unwrap().as_slice(), &[0.25, -0.25]);
        push_input_samples(&[0.5_f32, -0.5], &samples, usize::MAX, 3, &exceeded, Some(now + Duration::from_secs(1)), || now);
        assert!(exceeded.load(Ordering::Relaxed));
        assert_eq!(samples.lock().unwrap().as_slice(), &[0.25, -0.25]);
        push_input_samples(&[0.75_f32], &samples, usize::MAX, 3, &exceeded, Some(now + Duration::from_secs(1)), || now);
        assert_eq!(samples.lock().unwrap().as_slice(), &[0.25, -0.25]);
        assert_eq!(MAX_MICROPHONE_CAPTURE_BYTES, 32 * 1024 * 1024);
    }

    #[test]
    fn microphone_capture_sample_limit_respects_duration_and_hard_cap() {
        assert_eq!(
            max_microphone_capture_samples(Duration::from_secs(5), 48_000, 2),
            480_000
        );
        assert_eq!(
            max_microphone_capture_samples(Duration::from_secs(15), 384_000, 32),
            MAX_MICROPHONE_CAPTURE_BYTES / std::mem::size_of::<f32>()
        );
        assert_eq!(max_microphone_capture_samples(Duration::ZERO, 48_000, 2), 0);
    }

    #[test]
    fn mock_replay_covers_success_failure_timeout_and_interrupt() {
        let report = run_mock_conversation_replay();
        assert!(report.passed);
        assert_eq!(report.scenarios.len(), 5);
        assert!(report.scenarios.iter().all(|scenario| scenario.passed));
        assert_eq!(report.scenarios[0].points.len(), 5);
        assert_eq!(
            report.scenarios[0]
                .points
                .iter()
                .map(|point| point.event)
                .collect::<Vec<_>>(),
            vec![
                "stt_started",
                "stt_completed",
                "llm_completed",
                "tts_playback_started",
                "tts_completed"
            ]
        );
        assert_eq!(
            report.scenarios[0]
                .stage_metrics
                .iter()
                .map(|metric| (metric.stage, metric.outcome, metric.fixture_elapsed_ms))
                .collect::<Vec<_>>(),
            vec![
                ("stt", "success", 500),
                ("llm", "success", 800),
                ("tts", "success", 1_400)
            ]
        );
        assert_eq!(
            report.scenarios[1].points.last().unwrap().actual_state,
            "Idle"
        );
        assert_eq!(report.scenarios[1].stage_metrics[1].outcome, "error");
        assert_eq!(
            report.scenarios[2].points.last().unwrap().event,
            "stt_timed_out"
        );
        assert_eq!(report.scenarios[2].stage_metrics[0].outcome, "timeout");
        assert_eq!(
            report.scenarios[3].points.last().unwrap().event,
            "tts_interrupted"
        );
        assert_eq!(report.scenarios[3].stage_metrics[2].outcome, "interrupted");
        assert_eq!(
            report.scenarios[4].id,
            "muted_llm_reply_is_not_spoken_or_resumed"
        );
        assert!(!report.scenarios[4].audio_muted_final);
        assert!(!report.scenarios[4].speech_pending_final);
        assert_eq!(report.scenarios[4].suppressed_speech_count, 1);
        assert!(report.scenarios[4].tts_stop_requested);
        assert!(report.scenarios[4].bgm_stop_requested);
        for (scenario, expected) in report.scenarios.iter().zip(SCENARIOS.iter()) {
            assert_eq!(
                scenario.stage_metrics.len(),
                expected.expected_stage_metrics.len()
            );
            for (actual, expected) in scenario
                .stage_metrics
                .iter()
                .zip(expected.expected_stage_metrics)
            {
                assert_eq!(
                    (actual.stage, actual.outcome, actual.fixture_elapsed_ms),
                    (
                        expected.stage,
                        expected.outcome,
                        expected.fixture_elapsed_ms
                    ),
                    "stage metrics mismatch in {}",
                    scenario.id
                );
            }
        }
    }

    #[test]
    fn mock_replay_is_deterministic_and_explicit_about_its_scope() {
        let first = serde_json::to_value(run_mock_conversation_replay()).unwrap();
        let second = serde_json::to_value(run_mock_conversation_replay()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first["schema_version"], 7);
        assert_eq!(first["latency_basis"], "virtual_fixture_clock");
        assert_eq!(first["uses_real_provider"], false);
        assert_eq!(first["plays_audio"], false);
        assert_eq!(first["measures_wall_clock_latency"], false);
        assert!(first["scenarios"].as_array().is_some());
        assert_eq!(first["production_bgm_stop_observer"]["passed"], true);
        assert_eq!(
            first["tts_error_display_checks"].as_array().unwrap().len(),
            5
        );
    }

    #[test]
    fn mock_replay_report_contains_no_fixture_payload_text() {
        let report = serde_json::to_string(&run_mock_conversation_replay()).unwrap();
        let parsed: Value = serde_json::from_str(&report).unwrap();
        let keys = parsed["scenarios"][0]["points"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(keys.len(), 5);
        assert!(!report.contains("transcript"));
        assert!(!report.contains("prompt"));
        assert!(!report.contains("api_key"));
    }

    #[test]
    fn production_llm_discards_queued_success_when_stopped() {
        for reason in [None, Some("memory")] {
            let (send, receive) = mpsc::channel();
            send.send(Ok(GuardedReply {
                text: "返事です。\n<expression>happy</expression>".to_owned(),
                status: JapaneseGuardStatus::InitialAccepted,
            })).unwrap();
            let mut app = App::new();
            app.add_message::<AppEvent>()
                .insert_resource(ChatState {
                    pending: Some(Mutex::new(receive)),
                    llm_cancel: Some(Arc::new(AtomicBool::new(true))),
                    llm_cancel_reason: reason,
                    llm_started_at: Some(Instant::now()),
                    ..Default::default()
                })
                .insert_resource(AppSettings::default())
                .insert_resource(ResourceSafetyState::default())
                .insert_resource(AvatarExpression::default())
                .insert_resource(SpeechTaskLauncher(Arc::new(|_,_,_,_,_| panic!("discarded reply reached TTS"))))
                .add_systems(Update, receive_replies);
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.status, reason.unwrap_or("回答を中止し、端末側の処理が終了しました。"));
            assert!(state.messages.is_empty());
            assert!(state.speech_pending.is_none());
            assert!(state.pending.is_none() && state.llm_cancel.is_none());
            assert!(state.llm_started_at.is_none() && state.last_llm_latency_ms.is_some());
            assert!(state.pending_reply_latency.is_none());
            assert_eq!(app.world().resource::<AvatarExpression>().selected, crate::FaceExpression::Neutral);
        }
    }

    #[test]
    fn production_mute_publishes_both_stops_before_persisting_even_on_error() {
        let (speech, music) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let mut chat = ChatState {
            speech_pending: Some(Mutex::new(mpsc::channel().1)),
            speech_cancel: Some(speech.clone()),
            ..Default::default()
        };
        let mut bgm = BgmState::default();
        bgm.stop = Some(music.clone());
        let mut settings = AppSettings::default();
        let (tts, bgm_stop, save) = crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, true, |cfg| {
            assert!(cfg.audio_muted_on_start);
            assert!(speech.load(Ordering::Acquire));
            assert!(music.load(Ordering::Acquire));
            Err("synthetic failure".to_owned())
        });
        assert!(tts && bgm_stop && save.is_err() && chat.audio_muted);
        assert_eq!(chat.speech_cancel_reason, Some("mute"));
        assert_eq!(bgm.stop_reason, Some("mute"));
        let (tts, bgm_stop, save) = crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, false, |_| Ok(()));
        assert!(!tts && !bgm_stop && save.is_ok() && !chat.audio_muted);
        assert!(speech.load(Ordering::Acquire) && music.load(Ordering::Acquire));
    }

    #[test]
    fn production_stt_terminal_success_respects_cancel_and_draft_edits() {
        for (cancel, edited) in [(true, true), (true, false), (false, true), (false, false)] {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok("認識候補".to_owned())).unwrap();
            let draft = if edited { "手入力" } else { "開始時" };
            let mut app = App::new();
            app.add_message::<AppEvent>()
                .insert_resource(ChatState {
                    draft: draft.into(),
                    stt_initial_draft: Some("開始時".into()),
                    stt_pending: Some(Mutex::new(rx)),
                    stt_started_at: Some(Instant::now()),
                    stt_cancel: Some(Arc::new(AtomicBool::new(cancel))),
                    ..Default::default()
                })
                .add_systems(Update, crate::monitor_stt);
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.draft, draft);
            assert_eq!(crate::draft_for_submission(state), draft);
            assert_eq!(state.transcript_candidate.as_deref(), (!cancel).then_some("認識候補"));
            assert!(state.stt_pending.is_none() && state.stt_cancel.is_none());
            assert!(state.stt_initial_draft.is_none() && state.last_stt_latency_ms.is_some());
            assert!(state.pending.is_none());
        }
    }

    #[test]
    fn production_stt_selected_file_cancel_and_cleanup_do_not_require_a_device() {
        let cancelled = AtomicBool::new(true);
        assert_eq!(crate::transcribe_selected_wav_cancellable(String::new(), Default::default(), String::new(), Some(&cancelled)).unwrap_err(), crate::STT_CANCELLED_ERROR);
        for msg in ["選択したWAVファイルが空です", "WAVファイルが大きすぎます（上限256 MiB）"] {
            assert_eq!(crate::classify_stt_failure_stage(msg), "wav_input");
        }
        assert_eq!(crate::finish_stt_temp(Ok("ok".into()), Err(std::io::ErrorKind::NotFound.into())).unwrap(), "ok");
        let error = crate::finish_stt_temp(Ok("private".into()), Err(std::io::ErrorKind::PermissionDenied.into())).unwrap_err();
        assert_eq!(crate::classify_stt_failure_stage(&error), "cleanup");
        assert!(!error.contains("private"));
    }

    #[test]
    fn production_recording_trims_final_callback_but_rejects_excess_capacity() {
        let data = Arc::new(Mutex::new(Vec::new()));
        let exceeded = AtomicBool::new(false);
        let limit = crate::recording_sample_limit(Duration::from_millis(2), 1_000, 2).unwrap();
        assert_eq!(limit, 4);
        let now = std::time::Instant::now();
        push_input_samples(&[0.1_f32,0.2], &data, limit, 8, &exceeded, Some(now + Duration::from_secs(1)), || now);
        push_input_samples(&[0.3_f32,0.4,0.5,0.6], &data, limit, 8, &exceeded, Some(now + Duration::from_secs(1)), || now);
        push_input_samples(&[0.7_f32,0.8], &data, limit, 8, &exceeded, Some(now + Duration::from_secs(1)), || now);
        assert_eq!(data.lock().unwrap().as_slice(), &[0.1,0.2,0.3,0.4]);
        assert!(!exceeded.load(Ordering::Relaxed));
        assert!(crate::recording_sample_limit(Duration::from_secs(15), 384_000, 32).is_err());
    }

    #[test]
    fn production_audio_diagnostics_and_submit_share_busy_guard() {
        let mut state = ChatState { draft: "入力".into(), ..Default::default() };
        assert!(crate::can_start_voice_diagnostic(&state, false));
        assert!(crate::can_submit_draft(&state, false));
        assert!(!crate::can_submit_draft(&state, true));
        state.microphone_probe_pending = Some(Mutex::new(mpsc::channel().1));
        assert!(!crate::can_start_voice_diagnostic(&state, false));
        assert!(!crate::can_submit_draft(&state, false));
        state.microphone_probe_pending = None;
        state.microphone_probe_finished_at = Some(Instant::now());
        assert!(!crate::can_start_voice_diagnostic(&state, false));
        state.microphone_probe_finished_at = Some(Instant::now() - Duration::from_secs(5));
        assert!(crate::can_start_voice_diagnostic(&state, false));
        state.draft.clear();
        assert!(!crate::can_submit_draft(&state, false));
        let mut names = ["USB".to_owned(),"USB".to_owned(),"BT".to_owned()];
        crate::distinguish_device_labels(names.iter_mut(), "出力");
        assert_eq!(names, ["USB（同名出力 1）","USB（同名出力 2）","BT"]);
    }

    #[test]
    fn production_mute_pending_reply_is_sticky_and_route_changes_are_blocked() {
        let mut settings = AppSettings::default();
        let mut bgm = BgmState::default();
        let mut chat = ChatState { pending: Some(Mutex::new(mpsc::channel().1)), ..Default::default() };
        for emergency in [true, false] {
            chat.pending_reply_audio = Some(crate::ReplyAudio::capture(&settings, false));
            if emergency {
                assert!(crate::suppress_pending_reply_audio(&mut chat));
                assert!(!crate::suppress_pending_reply_audio(&mut chat));
            } else {
                for mute in [true, false] {
                    crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, mute, |_| Ok(())).2.unwrap();
                }
            }
            assert!(chat.pending_reply_audio.as_ref().unwrap().blocked_reason(&settings).is_some());
        }
        let selected = crate::ReplyAudio::capture(&settings, false);
        assert!(selected.blocked_reason(&settings).is_none());
        settings.tts_output_device_id = Some("test-only".into());
        assert!(selected.blocked_reason(&settings).is_some());
        assert!(crate::ReplyAudio::capture(&settings, true).blocked_reason(&settings).is_some());
        let (fallback, warning) = AppSettings::load_from_path(None);
        assert!(fallback.audio_muted_on_start && warning.is_some());
    }

    #[test]
    fn quiet_audio_gate_request_submitted_muted_stays_text_only_after_unmute() {
        for submitted_muted in [true, false] {
            let mut settings = AppSettings::default();
            let mut bgm = BgmState::default();
            let (send, receive) = mpsc::channel();
            let mut chat = ChatState {
                pending: Some(Mutex::new(receive)),
                audio_muted: submitted_muted,
                pending_reply_audio: Some(crate::ReplyAudio::capture(&settings, submitted_muted)),
                ..Default::default()
            };
            if submitted_muted {
                crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, false, |_| Ok(()))
                    .2
                    .unwrap();
            }
            assert!(!chat.audio_muted);
            send.send(Ok(GuardedReply {
                text: "試験用の返事です。".to_owned(),
                status: JapaneseGuardStatus::InitialAccepted,
            }))
            .unwrap();
            let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = launches.clone();
            let mut app = App::new();
            app.add_message::<AppEvent>()
                .insert_resource(chat)
                .insert_resource(settings)
                .insert_resource(ResourceSafetyState::default())
                .insert_resource(AvatarExpression::default())
                .insert_resource(SpeechTaskLauncher(Arc::new(move |_, _, _, _, _| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    crate::SpeechTask {
                        stages: std::sync::Arc::new(crate::speech_stage_timing::Stages::new(std::time::Instant::now())),
                        receiver: mpsc::channel().1,
                        cancel: Arc::new(AtomicBool::new(false)),
                        pinned_output: Default::default(),
                    }
                })))
                .add_systems(Update, receive_replies);
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.messages.len(), 1);
            assert_eq!(state.messages[0].text, "試験用の返事です。");
            assert!(state.pending.is_none() && state.pending_reply_audio.is_none());
            assert_eq!(state.speech_pending.is_some(), !submitted_muted);
            assert_eq!(launches.load(Ordering::Relaxed), usize::from(!submitted_muted));
        }
    }

    #[test]
    fn quiet_audio_gate_startup_corrupt_or_unreadable_settings_fail_muted_without_write() {
        let rng = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("aivtuber-quiet-{}-{rng}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let settings = root.join("settings.json");
        for (bytes, muted, warns) in [
            (br#"{"audio_muted_on_start":true}"#.as_slice(), true, false),
            (br#"{"audio_muted_on_start":false}"#.as_slice(), false, false),
            (br#"{"audio_muted_on_start":"wrong"}"#.as_slice(), true, true),
            (br#"{"audio_muted_on_start":"#.as_slice(), true, true),
        ] {
            std::fs::write(&settings, bytes).unwrap();
            let (loaded, warning) = AppSettings::load_from_path(Some(settings.clone()));
            assert_eq!(loaded.audio_muted_on_start, muted);
            assert_eq!(warning.is_some(), warns);
            assert_eq!(std::fs::read(&settings).unwrap(), bytes);
        }
        std::fs::remove_file(&settings).unwrap();
        let (missing, warning) = AppSettings::load_from_path(Some(settings.clone()));
        assert!(!missing.audio_muted_on_start && warning.is_none());
        assert!(!settings.exists());
        std::fs::create_dir(&settings).unwrap();
        let (unreadable, warning) = AppSettings::load_from_path(Some(settings.clone()));
        assert!(unreadable.audio_muted_on_start && warning.is_some());
        assert!(std::fs::read_dir(&settings).unwrap().next().is_none());
        let (unknown_path, warning) = AppSettings::load_from_path(None);
        assert!(unknown_path.audio_muted_on_start && warning.is_some());
        std::fs::remove_dir(settings).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn production_audio_worker_bounds_stderr_and_surfaces_unconfirmed_bgm_stop() {
        let input = std::io::Cursor::new(vec![b'a'; 128 * 1024]);
        let diagnostic = crate::drain_program_stderr(input).join().unwrap();
        assert_eq!(diagnostic.len(), 800);
        let (tx,rx) = mpsc::channel();
        tx.send(crate::bgm_route::WorkerResult::ReleaseUnconfirmed(Box::new(|| false))).ok().unwrap();
        let mut bgm = BgmState::default();
        bgm.result = Some(Mutex::new(rx));
        bgm.stop = Some(Arc::new(AtomicBool::new(true)));
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(bgm)
            .insert_resource(ChatState::default())
            .add_systems(Update, crate::poll_bgm_playback);
        app.update();
        let bgm = app.world().resource::<BgmState>();
        assert_eq!(bgm.status, crate::bgm_route::STOP_UNCONFIRMED);
        assert!(!bgm.ready_for_manual_play());
        assert!(bgm.result.is_none());
    }

    #[test]
    fn bgm_late_stop_does_not_turn_a_queued_completion_into_a_stop_ack() {
        use crate::bgm_route::{End, WorkerResult};
        let (tx, rx) = mpsc::channel();
        tx.send(WorkerResult::Ended(End::Completed)).ok().unwrap();
        let mut bgm = BgmState::default();
        bgm.result = Some(Mutex::new(rx));
        bgm.stop = Some(Arc::new(AtomicBool::new(false)));
        assert!(crate::request_bgm_stop(&mut bgm, "fixture_late"));
        let mut app = App::new();
        app.add_message::<AppEvent>().insert_resource(bgm).insert_resource(ChatState::default())
            .init_resource::<AppEventCapture>()
            .add_systems(Update, (poll_bgm_playback, capture_app_events).chain());
        app.update();
        assert!(app.world().resource::<BgmState>().ready_for_manual_play());
        let events = &app.world().resource::<AppEventCapture>().0;
        assert!(events.iter().any(|e| e.event == "bgm_completed"));
        assert!(!events.iter().any(|e| e.event == "bgm_stopped"));
    }

    #[test]
    fn bgm_ducking_uses_output_not_synthesis_or_microphone_and_bgm_stop_preserves_tts() {
        let (mic_tx, mic_rx) = mpsc::channel();
        mic_tx.send(Ok(0.95)).unwrap();
        let (_voice_tx, voice_rx) = mpsc::channel();
        let mut chat = ChatState {
            microphone_probe_pending: Some(Mutex::new(mic_rx)),
            speech_pending: Some(Mutex::new(voice_rx)),
            speech_cancel: Some(Arc::new(AtomicBool::new(false))),
            ..ChatState::default()
        };
        chat.speech_amplitude.store(0.95_f32.to_bits(), Ordering::Relaxed);
        assert!(!crate::bgm_speech_is_playing(&chat));
        chat.speech_playback_elapsed_ms.store(28, Ordering::Relaxed);
        assert!(crate::bgm_speech_is_playing(&chat));
        let mut bgm = BgmState::default();
        bgm.stop = Some(Arc::new(AtomicBool::new(false)));
        assert!(crate::request_bgm_stop(&mut bgm, "fixture_bgm_only"));
        assert!(crate::bgm_speech_is_playing(&chat));
        assert_eq!(chat.speech_playback_elapsed_ms.load(Ordering::Relaxed), 28);
        assert!(!chat.speech_cancel.as_ref().unwrap().load(Ordering::Acquire));
        chat.speech_pending = None;
        assert!(!crate::bgm_speech_is_playing(&chat));
    }

    #[test]
    fn bgm_unmute_never_starts_another_player_even_after_release() {
        let mut chat = ChatState::default();
        let mut settings = AppSettings::default();
        let mut bgm = BgmState::default();
        let stopped = Arc::new(AtomicBool::new(false));
        bgm.stop = Some(stopped.clone());
        assert!(crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, true, |_| Ok(())).1);
        assert!(!crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, false, |_| Ok(())).1);
        assert!(stopped.load(Ordering::Acquire));
        assert!(!bgm.ready_for_manual_play());
        bgm.stop = None; // owned player is now released
        assert!(!crate::apply_audio_mute(&mut chat, &mut settings, &mut bgm, false, |_| Ok(())).1);
        assert!(bgm.ready_for_manual_play());
        assert!(bgm.worker.is_none());
        assert!(bgm.active_gain.is_none());
    }

    #[test]
    fn bgm_waits_for_owned_player_release_and_never_autoplays_successor() {
        use crate::bgm_route::WorkerResult;
        let (tx, rx) = mpsc::channel();
        let released = Arc::new(AtomicBool::new(false));
        let probe = released.clone();
        tx.send(WorkerResult::ReleaseUnconfirmed(Box::new(move || probe.load(Ordering::Acquire)))).ok().unwrap();
        let mut bgm = BgmState::default();
        bgm.result = Some(Mutex::new(rx));
        bgm.stop = Some(Arc::new(AtomicBool::new(true)));
        let mut app = App::new();
        app.add_message::<AppEvent>().insert_resource(bgm).insert_resource(ChatState::default())
            .init_resource::<AppEventCapture>()
            .add_systems(Update, (poll_bgm_playback, capture_app_events).chain());
        app.update();
        app.update();
        assert!(!app.world().resource::<BgmState>().ready_for_manual_play());
        released.store(true, Ordering::Release);
        app.update();
        app.update();
        let bgm = app.world().resource::<BgmState>();
        assert!(bgm.ready_for_manual_play());
        assert!(bgm.worker.is_none());
        assert!(tx.send(WorkerResult::Failed("late old track".into())).is_err());
        let events = &app.world().resource::<AppEventCapture>().0;
        assert!(events.iter().any(|e| e.event == "bgm_release_confirmed"));
        assert!(!events.iter().any(|e| matches!(e.event, "bgm_started" | "bgm_stopped")));
    }

    #[test]
    fn production_camera_preserves_only_identified_device_calibration_on_restart() {
        let mut settings = AppSettings::default();
        settings.camera_face_neutral_calibrated = true;
        settings.camera_mouth_neutral_baseline = 0.25;
        settings.camera_face_neutral_device_id = Some("test".into());
        crate::reset_unidentified_camera_calibration(&mut settings);
        assert!(settings.camera_face_neutral_calibrated);
        settings.camera_face_neutral_device_id = None;
        crate::reset_unidentified_camera_calibration(&mut settings);
        assert!(!settings.camera_face_neutral_calibrated);
        assert_eq!(settings.camera_mouth_neutral_baseline, 0.0);
    }

    #[test]
    fn production_chat_keeps_only_accepted_turns_and_restores_unedited_drafts() {
        let mut state = ChatState::default();
        let target = crate::conversation_target(&AppSettings::default());
        crate::select_conversation(&mut state, target.clone());
        for (draft, accepted) in [("",false), ("次",false), ("",true)] {
            state.draft = draft.into();
            state.pending_user_message = Some(ChatMessage { requested_model: None, role: "user", text: "依頼".into() });
            if accepted {
                assert!(crate::commit_pending_history(&mut state, Some(target.clone()), "返信".into(), None).is_some());
            } else {
                crate::recover_failed_pending_turn(&mut state, Some(&target), &target, crate::RetryDraftReason::TimedOut);
            }
            assert_eq!(state.messages.len(), 2 * usize::from(accepted));
            assert!(state.pending_user_message.is_none());
            assert_eq!(state.draft, if !accepted && draft.is_empty() { "依頼" } else { draft });
        }
    }

    #[test]
    fn production_chat_history_and_local_drafts_are_scoped() {
        let mut settings = AppSettings::default();
        let first = settings.active_persona_profile_id.clone();
        let mut state = ChatState::default();
        crate::select_conversation(&mut state, crate::conversation_target(&settings));
        state.messages.push(ChatMessage { requested_model: None, role: "user", text: "最初の会話".into() });
        state.draft = "編集中".into();
        state.transcript_candidate = Some("候補".into());
        settings.persona_profiles.push(crate::PersonaProfile { id: "second".into(), ..Default::default() });
        settings.active_persona_profile_id = "second".into();
        crate::switch_profile_conversation(&mut state, &first, &settings);
        assert!(state.draft.is_empty() && state.transcript_candidate.is_none() && state.messages.is_empty());
        for n in 0..12 {
            settings.ollama_url = format!("http://localhost:{n}");
            crate::select_conversation(&mut state, crate::conversation_target(&settings));
        }
        assert_eq!(state.profile_history_cache.len(), 1);
        assert_eq!(state.evicted_histories, 0);
        settings.ollama_url = AppSettings::default().ollama_url;
        settings.active_persona_profile_id = first.clone();
        crate::switch_profile_conversation(&mut state, "second", &settings);
        assert_eq!(state.draft, "編集中");
        assert_eq!(state.transcript_candidate.as_deref(),Some("候補"));
        assert_eq!(state.messages.len(),1);
        settings.llm_provider = crate::LlmProvider::OpenAiCompatible;
        crate::select_conversation(&mut state, crate::conversation_target(&settings));
        assert!(state.messages.is_empty());
        settings.llm_provider = crate::LlmProvider::Ollama;
        crate::select_conversation(&mut state, crate::conversation_target(&settings));
        assert_eq!(state.messages[0].text,"最初の会話");
    }

    #[test]
    fn production_chat_legacy_mlx_endpoint_and_request_budget_are_independent() {
        let mut settings: AppSettings = serde_json::from_str(r#"{"llm_provider":"mlx_lm_server","openai_compatible_url":"http://127.0.0.1:8191/v1"}"#).unwrap();
        crate::migrate_mlx_lm_url(&mut settings);
        settings.openai_compatible_url = "https://example.test/v1".into();
        assert_eq!(crate::conversation_target(&settings).endpoint, "http://127.0.0.1:8191/v1/chat/completions");
        settings.llm_provider = crate::LlmProvider::OpenAiCompatible;
        assert_eq!(crate::conversation_target(&settings).endpoint, "https://example.test/v1/chat/completions");
        let count = std::sync::atomic::AtomicU32::new(0);
        let start = Instant::now();
        assert!(crate::claim_llm_attempt(&count, start - crate::TOTAL_LLM_TIMEOUT).is_err());
        for attempt in 1..=3 {
            assert_eq!(crate::claim_llm_attempt(&count, start).unwrap().0, attempt);
        }
        assert!(crate::claim_llm_attempt(&count, start).is_err());
    }

    #[cfg(feature = "candle")]
    #[test]
    fn production_chat_candle_context_floor_preserves_the_original_question() {
        let history: Vec<(String,String)> = ["user","assistant","user","assistant","user"].into_iter().map(|role| (role.into(),String::new())).collect();
        assert_eq!(aivtuber_candle_qwen2::required_history_start(&history, true), Some(2));
        assert_eq!(aivtuber_candle_qwen2::required_history_start(&history, false), Some(4));
        assert_eq!(aivtuber_candle_qwen2::required_history_start(&history[4..], true), None);
    }

    #[test]
    fn production_chat_quality_constraints_do_not_depend_on_language_or_prompt_wording() {
        assert!(crate::counting_reply_covers_range("１、２、３です。", 1, 3));
        assert!(!crate::counting_reply_covers_range("１、３です。", 1, 3));
        assert!(!crate::contains_template_placeholder("[ゲームの紹介] [質問コーナー]"));
        assert!(crate::contains_template_placeholder("[あなたの名前]"));
        let history = [("user".into(), "Reply in English in one sentence.".into())];
        assert!(crate::repair_japanese_reply("One. Two.".into(), &history, "", |_| panic!()).is_err());
        assert!(crate::repair_japanese_reply("Version 2.1 is ready.".into(), &history, "", |_| panic!()).is_ok());
        let mut settings = AppSettings::default();
        settings.normalize_persona_profiles();
        settings.persona_profiles[0].positive_prompt = "言い換えた設定".into();
        settings.normalize_persona_profiles();
        assert_eq!(settings.persona_profiles[0].restrict_self_introduction, Some(true));
    }

    #[test]
    fn production_irodori_wait_is_interruptible_and_preserves_the_final_error_kind() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        assert!(!runtime.block_on(crate::wait_irodori_retry(
            Arc::new(AtomicBool::new(true)),
            std::time::Duration::from_secs(5),
        )));
        let timeout = crate::irodori_readiness_timeout_error(Some(crate::irodori_tts::ReadinessError::Http(503)));
        assert!(timeout.contains("HTTP 503"));
        assert!(crate::irodori_readiness_timeout_error(None).contains("モデルID"));
        assert!(crate::run_irodori_probe_transition_replay().passed);
    }

    #[test]
    fn production_vrma_requires_a_playing_node_and_retires_finished_sources() {
        use bevy::prelude::{AnimationNodeIndex, AnimationPlayer};
        let mut app = App::new();
        app.add_message::<AppEvent>().add_systems(Update, crate::monitor_vrma_playback);
        let vrm = app.world_mut().spawn_empty().id();
        let player = app.world_mut().spawn(AnimationPlayer::default()).id();
        let node = AnimationNodeIndex::new(1);
        let make_source = |app: &mut App, node| app.world_mut().spawn(crate::VrmaPlayback {
            vrm, node, players: vec![player],
        }).id();
        let first = make_source(&mut app, node);
        let path = std::path::PathBuf::from("sample.vrma");
        let mut avatar = AvatarState {
            entities: vec![vrm],
            path: Some("sample.vrm".into()),
            ..Default::default()
        };
        assert!(crate::can_select_vrma(&avatar, false));
        assert!(!crate::can_select_vrma(&avatar, true));
        avatar.vrma_source_entities.push(first);
        avatar.vrma_pending_entity = Some(first);
        avatar.vrma_pending_path = Some(path.clone());
        assert!(crate::can_stop_vrma(&avatar) && crate::vrma_busy(&avatar));
        app.insert_resource(avatar);
        app.update();
        let avatar = app.world().resource::<AvatarState>();
        assert!(avatar.vrma_entity.is_none() && avatar.vrma_load_error.is_some());
        app.update();
        assert!(app.world().get_entity(first).is_err());
        let current = make_source(&mut app, node);
        app.world_mut().get_mut::<AnimationPlayer>(player).unwrap().play(node);
        {
            let mut avatar = app.world_mut().resource_mut::<AvatarState>();
            avatar.vrma_source_entities.push(current);
            avatar.vrma_pending_entity = Some(current);
            avatar.vrma_pending_path = Some(path.clone());
        }
        app.update();
        assert_eq!(app.world().resource::<AvatarState>().vrma_entity, Some(current));
        let replacement_node = AnimationNodeIndex::new(2);
        let replacement = make_source(&mut app, replacement_node);
        app.world_mut().get_mut::<AnimationPlayer>(player).unwrap().play(replacement_node);
        {
            let mut avatar = app.world_mut().resource_mut::<AvatarState>();
            avatar.vrma_source_entities.push(replacement);
            avatar.vrma_pending_entity = Some(replacement);
            avatar.vrma_pending_path = Some(path);
        }
        app.update();
        app.update();
        assert_eq!(app.world().resource::<AvatarState>().vrma_source_entities, [current, replacement]);
        app.world_mut().get_mut::<AnimationPlayer>(player).unwrap().stop(node);
        app.update();
        assert!(app.world().get_entity(current).is_err());
        assert_eq!(app.world().resource::<AvatarState>().vrma_source_entities, [replacement]);
        app.world_mut().resource_mut::<AvatarState>().vrma_stopping = true;
        app.update();
        assert!(app.world().resource::<AvatarState>().vrma_stopping);
        app.world_mut().get_mut::<AnimationPlayer>(player).unwrap().stop(replacement_node);
        app.update();
        let avatar = app.world().resource::<AvatarState>();
        assert!(avatar.vrma_source_entities.is_empty());
        assert!(avatar.vrma_entity.is_none() && !crate::vrma_busy(avatar));
    }

    #[test]
    fn production_preset_edit_is_transactional_and_scene_voice_is_optional() {
        let mut settings = AppSettings::default();
        settings.voice = "保存した声".to_owned();
        settings.normalize_persona_profiles();
        let profile = settings.active_persona_profile_id.clone();
        let saved = crate::capture_persona_tts_profile(&settings).unwrap();
        settings.persona_profiles.iter_mut().find(|item| item.id == profile).unwrap().tts = Some(saved);
        let avatar = AvatarState { path: Some("demo.vrm".into()), ..Default::default() };
        let camera = crate::AvatarCamera {
            orbit_yaw_radians: 1.25, orbit_pitch_radians: -0.25, ..Default::default()
        };
        let mut preset = crate::capture_show_preset(
            "対談".to_owned(), &settings, &avatar, &camera, &crate::AvatarViewMode::default()
        ).unwrap();
        let mut restored = crate::AvatarCamera::default();
        crate::apply_show_orbit(&mut restored, &preset);
        assert_eq!(restored.orbit_yaw_radians, 1.25);
        assert_eq!(restored.orbit_pitch_radians, -0.25);
        preset.camera_orbit_yaw_radians = None;
        preset.camera_orbit_pitch_radians = None;
        preset.tts = None;
        restored.orbit_pitch_radians = 0.1;
        crate::apply_show_orbit(&mut restored, &preset);
        assert_eq!(restored.orbit_pitch_radians, 0.1);
        settings.voice = "現在の声".to_owned();
        assert!(crate::activate_profile_for_scene(&mut settings, &profile, preset.tts.is_some()));
        assert_eq!(settings.voice, "現在の声");
        assert!(crate::activate_persona_profile(&mut settings, &profile));
        assert_eq!(settings.voice, "保存した声");
        assert!(crate::commit_preset_change(
            &mut settings, |candidate| candidate.show_presets.push(preset.clone()),
            |_| Err("保存不可".into()),
        ).is_err());
        assert!(crate::referencing_shows(&settings, &profile).is_empty());
        crate::commit_preset_change(
            &mut settings, |candidate| candidate.show_presets.push(preset), |_| Ok(()),
        ).unwrap();
        assert_eq!(crate::referencing_shows(&settings, &profile), ["対談"]);
        assert!(!crate::restart_confirmation_allowed(&ChatState::default(), true));
    }

    #[test]
    fn production_camera_reset_ignores_modified_restart_keys() {
        use bevy::prelude::{ButtonInput, KeyCode};
        let mut keys = ButtonInput::default();
        keys.press(KeyCode::KeyR);
        assert!(crate::unmodified_camera_reset(&keys));
        for modifier in [KeyCode::SuperLeft, KeyCode::SuperRight, KeyCode::ControlLeft, KeyCode::ShiftRight, KeyCode::AltLeft] {
            keys.press(modifier);
            assert!(!crate::unmodified_camera_reset(&keys));
            keys.release(modifier);
        }
    }

    #[test]
    fn production_speech_failure_never_infers_cancellation_from_display_text() {
        let label = SpeechFailure::Cancelled(None).to_string();
        assert!(matches!(SpeechFailure::from(label), SpeechFailure::Failed(_)));
        for remote in [crate::tts_failure::RemoteStop::Sent, crate::tts_failure::RemoteStop::Acknowledged] {
            let (tx, rx) = mpsc::channel();
            tx.send(Err(SpeechFailure::Cancelled(Some(remote)))).unwrap();
            let mut app = App::new();
            app.add_message::<AppEvent>().insert_resource(ChatState {
                speech_pending: Some(Mutex::new(rx)),
                ..Default::default()
            }).add_systems(Update, monitor_speech);
            app.update();
            assert!(app.world().resource::<ChatState>().status.contains(remote.label()));
        }
    }

    #[test]
    fn production_llm_reply_stays_with_dispatch_history_after_provider_switch() {
        let a = AppSettings { llm_provider: crate::LlmProvider::Ollama, model: "A".into(), ..AppSettings::default() };
        let b = AppSettings { llm_provider: crate::LlmProvider::OpenAiCompatible, model: "B".into(), ..a.clone() };
        let origin = crate::conversation_target(&a);
        let current = crate::conversation_target(&b);
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(GuardedReply { text: "元への応答".into(), status: JapaneseGuardStatus::InitialAccepted })).unwrap();
        let mut state = ChatState::default();
        crate::select_conversation(&mut state, origin.clone());
        state.messages.push(ChatMessage { requested_model: None, role: "user", text: "前の質問".into() });
        state.messages.push(ChatMessage { requested_model: None, role: "assistant", text: "元の履歴".into() });
        state.pending_user_message = Some(ChatMessage { requested_model: None, role: "user", text: "元への質問".into() });
        state.pending_history_target = Some(origin.clone());
        state.pending = Some(Mutex::new(rx));
        crate::select_conversation(&mut state, current);
        state.messages.push(ChatMessage { requested_model: None, role: "user", text: "現在の履歴".into() });
        let mut app = App::new();
        app.add_message::<AppEvent>().insert_resource(state).insert_resource(b)
            .insert_resource(ResourceSafetyState::default()).insert_resource(AvatarExpression::default())
            .insert_resource(SpeechTaskLauncher(Arc::new(|_, _, _, _, _| panic!("hidden reply must not launch speech")))).add_systems(Update, receive_replies);
        app.update();
        let mut state = app.world_mut().resource_mut::<ChatState>();
        assert!(!state.audio_muted && state.speech_pending.is_none());
        assert_eq!(state.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["現在の履歴"]);
        assert!(state.pending_user_message.is_none() && state.pending_history_target.is_none());
        crate::select_conversation(&mut state, origin);
        assert_eq!(state.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["前の質問", "元の履歴", "元への質問", "元への応答"]);
    }

    #[test]
    fn production_reanswer_replaces_only_latest_answer_and_preserves_draft_on_success_or_failure() {
        for succeeds in [false, true] {
            let settings = AppSettings::default();
            let target = crate::conversation_target(&settings);
            let mut state = ChatState { draft: "入力中の文".into(), audio_muted: true, ..Default::default() };
            crate::select_conversation(&mut state, target.clone());
            state.messages = vec![
                ChatMessage { requested_model: None, role: "user", text: "同じ質問".into() },
                ChatMessage { requested_model: None, role: "assistant", text: "元の回答".into() },
            ];
            let pair = crate::last_completed_pair(&state.messages).unwrap();
            let outgoing = crate::chat_request_history(&mut state, target, pair.user.clone(), Some(pair));
            assert_eq!(outgoing.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["同じ質問"]);
            assert_eq!(state.messages[1].text, "元の回答");
            assert!(state.pending_user_message.is_none());
            let (tx, rx) = mpsc::channel();
            state.pending = Some(Mutex::new(rx));
            let result = if succeeds {
                Ok(GuardedReply { text: "新しい回答".into(), status: JapaneseGuardStatus::InitialAccepted })
            } else {
                Err(GuardFailure { message: "模擬エラー".into(), status: None })
            };
            tx.send(result).unwrap();
            let mut app = App::new();
            app.add_message::<AppEvent>().insert_resource(state).insert_resource(settings)
                .insert_resource(ResourceSafetyState::default()).insert_resource(AvatarExpression::default())
                .insert_resource(SpeechTaskLauncher(Arc::new(|_, _, _, _, _| panic!("test must not launch speech"))))
                .add_systems(Update, receive_replies);
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.messages.len(), 2);
            assert_eq!(state.messages[0].text, "同じ質問");
            assert_eq!(state.messages[1].text, if succeeds { "新しい回答" } else { "元の回答" });
            assert_eq!(state.draft, "入力中の文");
            assert!(state.pending_reanswer.is_none() && state.speech_pending.is_none());
        }
    }

    #[test]
    fn production_llm_receiver_handles_cancellation_without_starting_tts() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Err(GuardFailure {
                message: "fixture cancellation".to_owned(),
                status: Some(JapaneseGuardStatus::CorrectionRequestFailed),
            }))
            .unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let state = ChatState {
            pending: Some(Mutex::new(receiver)),
            llm_cancel: Some(cancel),
            llm_started_at: Some(Instant::now()),
            draft: "keep this input".to_owned(),
            ..ChatState::default()
        };
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(state)
            .insert_resource(AppSettings::default())
            .insert_resource(ResourceSafetyState::default())
            .insert_resource(AvatarExpression::default())
            .insert_resource(SpeechTaskLauncher::default())
            .add_systems(Update, receive_replies);

        app.update();
        let state = app.world().resource::<ChatState>();
        assert_eq!(state.status, "回答を中止しました。");
        assert_eq!(state.guard_status, "日本語チェック: 中止");
        assert_eq!(state.draft, "keep this input");
        assert!(state.pending.is_none());
        assert!(state.llm_cancel.is_none());
        assert!(state.messages.is_empty());
        assert!(state.speech_pending.is_none());
    }

    #[test]
    fn production_llm_receiver_surfaces_worker_failure_without_echoing_request() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Err(GuardFailure {
                message: "fixture LLM failure".to_owned(),
                status: Some(JapaneseGuardStatus::CorrectionRequestFailed),
            }))
            .unwrap();
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                pending: Some(Mutex::new(receiver)),
                llm_cancel: Some(Arc::new(AtomicBool::new(false))),
                llm_started_at: Some(Instant::now()),
                draft: "private request fixture".to_owned(),
                ..ChatState::default()
            })
            .insert_resource(AppSettings::default())
            .insert_resource(ResourceSafetyState::default())
            .insert_resource(AvatarExpression::default())
            .insert_resource(SpeechTaskLauncher::default())
            .add_systems(Update, receive_replies);

        app.update();
        let state = app.world().resource::<ChatState>();
        assert_eq!(state.status, "fixture LLM failure");
        assert_eq!(
            state.guard_status,
            JapaneseGuardStatus::CorrectionRequestFailed.label()
        );
        assert_eq!(state.draft, "private request fixture");
        assert!(state.pending.is_none());
        assert!(state.llm_cancel.is_none());
        assert!(state.speech_pending.is_none());
        assert!(state.messages.is_empty());
    }

    #[test]
    fn production_llm_receiver_clears_disconnected_worker() {
        let (sender, receiver) = mpsc::channel::<Result<GuardedReply, GuardFailure>>();
        drop(sender);
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                pending: Some(Mutex::new(receiver)),
                llm_cancel: Some(Arc::new(AtomicBool::new(false))),
                llm_started_at: Some(Instant::now()),
                draft: "preserved after disconnect".to_owned(),
                ..ChatState::default()
            })
            .insert_resource(AppSettings::default())
            .insert_resource(ResourceSafetyState::default())
            .insert_resource(AvatarExpression::default())
            .insert_resource(SpeechTaskLauncher::default())
            .add_systems(Update, receive_replies);

        app.update();
        let state = app.world().resource::<ChatState>();
        assert_eq!(state.status, "LLM処理が予期せず終了しました。");
        assert_eq!(state.draft, "preserved after disconnect");
        assert!(state.pending.is_none());
        assert!(state.llm_cancel.is_none());
        assert!(state.last_llm_latency_ms.is_some());
        assert!(state.speech_pending.is_none());
    }

    #[test]
    fn production_llm_reply_flows_through_mock_tts_to_completion() {
        let (llm_sender, llm_receiver) = mpsc::channel();
        llm_sender
            .send(Ok(GuardedReply {
                text: "こんにちは。".to_owned(),
                status: JapaneseGuardStatus::InitialAccepted,
            }))
            .unwrap();
        let spoken_text = Arc::new(Mutex::new(Vec::new()));
        let captured_spoken_text = spoken_text.clone();
        let speech_launcher = SpeechTaskLauncher(Arc::new(
            move |text, _settings, amplitude, vowel, playback_elapsed_ms| {
                captured_spoken_text.lock().unwrap().push(text);
                amplitude.store(0.5_f32.to_bits(), Ordering::Relaxed);
                vowel.store(3, Ordering::Relaxed);
                playback_elapsed_ms.store(1, Ordering::Relaxed);
                let (sender, receiver) = mpsc::channel();
                sender.send(Ok(())).unwrap();
                SpeechTask {
                    stages: std::sync::Arc::new(crate::speech_stage_timing::Stages::new(std::time::Instant::now())),
                    receiver,
                    cancel: Arc::new(AtomicBool::new(false)),
                    pinned_output: Default::default(),
                }
            },
        ));
        let amplitude = Arc::new(AtomicU32::new(0.7_f32.to_bits()));
        let vowel = Arc::new(AtomicU32::new(2));
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                pending: Some(Mutex::new(llm_receiver)),
                llm_cancel: Some(Arc::new(AtomicBool::new(false))),
                llm_started_at: Some(Instant::now()),
                speech_amplitude: amplitude.clone(),
                speech_vowel: vowel.clone(),
                ..ChatState::default()
            })
            .insert_resource(AppSettings::default())
            .insert_resource(ResourceSafetyState::default())
            .insert_resource(AvatarExpression::default())
            .insert_resource(speech_launcher)
            .add_systems(Update, (receive_replies, monitor_speech).chain());

        app.update();

        let state = app.world().resource::<ChatState>();
        assert_eq!(
            spoken_text.lock().unwrap().as_slice(),
            &["こんにちは。".to_owned()]
        );
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].role, "assistant");
        assert_eq!(state.messages[0].text, "こんにちは。");
        assert_eq!(state.status, crate::tts_failure::SPEECH_CALLBACK_ENDED);
        assert!(state.pending.is_none());
        assert!(state.speech_pending.is_none());
        assert!(state.speech_backend.is_none());
        assert!(state.last_llm_latency_ms.is_some());
        assert!(state.last_speech_latency_ms.is_some());
        assert!(!Arc::ptr_eq(&state.speech_amplitude, &amplitude));
        assert!(!Arc::ptr_eq(&state.speech_vowel, &vowel));
        assert_eq!(state.speech_amplitude.load(Ordering::Relaxed), 0.0_f32.to_bits());
        assert_eq!(state.speech_vowel.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn production_llm_reply_surfaces_mock_tts_failure() {
        let (llm_sender, llm_receiver) = mpsc::channel();
        llm_sender
            .send(Ok(GuardedReply {
                text: "音声テスト。".to_owned(),
                status: JapaneseGuardStatus::InitialAccepted,
            }))
            .unwrap();
        let speech_launcher = SpeechTaskLauncher(Arc::new(
            |_text, _settings, _amplitude, _vowel, _playback_elapsed_ms| {
                let (sender, receiver) = mpsc::channel();
                sender
                    .send(Err(SpeechFailure::Failed("fixture output disconnected".to_owned())))
                    .unwrap();
                SpeechTask {
                    stages: std::sync::Arc::new(crate::speech_stage_timing::Stages::new(std::time::Instant::now())),
                    receiver,
                    cancel: Arc::new(AtomicBool::new(false)),
                    pinned_output: Default::default(),
                }
            },
        ));
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                pending: Some(Mutex::new(llm_receiver)),
                llm_cancel: Some(Arc::new(AtomicBool::new(false))),
                llm_started_at: Some(Instant::now()),
                ..ChatState::default()
            })
            .insert_resource(AppSettings::default())
            .insert_resource(ResourceSafetyState::default())
            .insert_resource(AvatarExpression::default())
            .insert_resource(speech_launcher)
            .add_systems(Update, (receive_replies, monitor_speech).chain());

        app.update();

        let state = app.world().resource::<ChatState>();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].role, "assistant");
        assert_eq!(state.messages[0].text, "音声テスト。");
        assert_eq!(state.status, FIXTURE_SAFE_TTS_FAILURE_STATUS);
        assert!(!state.status.contains("fixture output disconnected"));
        assert!(state.pending.is_none());
        assert!(state.speech_pending.is_none());
        assert!(state.speech_backend.is_none());
        assert!(state.last_speech_latency_ms.is_some());
    }

    #[test]
    fn production_tts_monitor_surfaces_completion_and_failure() {
        for (result, playback_elapsed_ms, expected_status) in [
            (Ok(()), 1, crate::tts_failure::SPEECH_CALLBACK_ENDED),
            (Ok(()), 0, crate::tts_failure::SPEECH_WORKER_ENDED),
            (
                Err(SpeechFailure::Failed("fixture synthesis failure".to_owned())),
                0,
                FIXTURE_SAFE_TTS_FAILURE_STATUS,
            ),
        ] {
            let (sender, receiver) = mpsc::channel();
            sender.send(result).unwrap();
            let mut app = App::new();
            app.add_message::<AppEvent>()
                .insert_resource(ChatState {
                    speech_pending: Some(Mutex::new(receiver)),
                    speech_backend: Some(TtsBackend::MacOs),
                    speech_started_at: Some(Instant::now()),
                    speech_playback_elapsed_ms: Arc::new(AtomicU32::new(playback_elapsed_ms)),
                    ..ChatState::default()
                })
                .add_systems(Update, monitor_speech);

            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.status, expected_status);
            assert!(!state.status.contains("fixture synthesis failure"));
            assert!(state.speech_pending.is_none());
            assert!(state.last_speech_latency_ms.is_some());
            assert!(state.speech_backend.is_none());
        }
    }

    #[test]
    fn production_tts_monitor_distinguishes_cancellation_and_resets_mouth() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Err(SpeechFailure::Cancelled(None)))
            .unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let amplitude = Arc::new(std::sync::atomic::AtomicU32::new(0.75_f32.to_bits()));
        let vowel = Arc::new(std::sync::atomic::AtomicU32::new(2));
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                speech_pending: Some(Mutex::new(receiver)),
                speech_cancel: Some(cancel),
                speech_backend: Some(TtsBackend::MacOs),
                speech_started_at: Some(Instant::now()),
                speech_amplitude: amplitude.clone(),
                speech_vowel: vowel.clone(),
                ..ChatState::default()
            })
            .add_systems(Update, monitor_speech);

        app.update();
        let state = app.world().resource::<ChatState>();
        assert_eq!(state.status, "読み上げを中止しました。");
        assert!(state.speech_pending.is_none());
        assert!(state.speech_cancel.is_none());
        assert!(state.speech_backend.is_none());
        assert_eq!(
            state.speech_amplitude.load(Ordering::Relaxed),
            0.0_f32.to_bits()
        );
        assert_eq!(state.speech_vowel.load(Ordering::Relaxed), 5);
        assert!(state.last_speech_latency_ms.is_some());
    }

    #[cfg(target_os = "macos")]
    fn speech_terminal_fixture() -> (App, mpsc::Sender<Result<(), SpeechFailure>>, PathBuf) {
        let (tx, rx) = mpsc::channel();
        let mut chat = ChatState {
            speech_pending: Some(Mutex::new(rx)),
            speech_cancel: Some(Arc::new(AtomicBool::new(false))),
            speech_started_at: Some(Instant::now()),
            ..ChatState::default()
        };
        let path = std::env::temp_dir().join(format!(
            "vomora-terminal-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        chat.obs_captions = ObsCaptions::fixture_from_settings_path(Some(path.join("settings.toml")));
        chat.obs_captions.set_enabled(true);
        assert!(chat.obs_captions.enabled);
        let id = crate::obs_captions::PlaybackId::from_clock(&chat.speech_playback_elapsed_ms);
        chat.obs_captions.prepare_ai(id, "only the fixture caption");
        chat.studio.start_speech(&AppSettings::default());
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(chat)
            .init_resource::<AppEventCapture>()
            .add_systems(Update, (monitor_speech, capture_app_events).chain());
        (app, tx, path)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_terminal_stop_and_queued_success_respect_both_observation_orders() {
        for stop_first in [false, true] {
            let (mut app, tx, path) = speech_terminal_fixture();
            let caption = {
                let chat = app.world().resource::<ChatState>();
                chat.speech_playback_elapsed_ms.store(42, Ordering::Relaxed);
                chat.obs_captions.path().unwrap().to_owned()
            };
            tx.send(Ok(())).unwrap();
            if stop_first {
                let mut state = app.world_mut().resource_mut::<ChatState>();
                state.emergency_speech_stop.observe_request(Instant::now());
                assert!(request_speech_cancel(&mut state, "fixture_stop"));
            }
            app.update();
            {
                let state = app.world().resource::<ChatState>();
                assert!(state.speech_pending.is_none());
                assert_eq!(state.studio.last_speech_category(), Some(if stop_first { "ended_after_stop" } else { "completed" }));
                assert_eq!(state.emergency_speech_stop.label(Instant::now()),
                    stop_first.then_some("処理完了（取消応答なし）"));
                assert_eq!(fs::read_to_string(&caption).unwrap().contains("fixture"), !stop_first);
            }
            if !stop_first {
                let mut state = app.world_mut().resource_mut::<ChatState>();
                assert!(!request_speech_cancel(&mut state, "fixture_late_stop"));
                assert_eq!(state.status, tts_failure::SPEECH_CALLBACK_ENDED);
            }
            app.update();
            let events = &app.world().resource::<AppEventCapture>().0;
            assert_eq!(events.iter().filter(|e| e.event == "playback_completed").count(), usize::from(!stop_first));
            assert_eq!(events.iter().filter(|e| e.event == "speech_ended_after_stop").count(), usize::from(stop_first));
            assert!(!events.iter().any(|e| e.event == "speech_cancelled"));
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn v0537_monitor_accepts_same_poll_terminal_only_with_matching_callback_clock() {
        for elapsed in [0, 10] {
            let (mut app, tx, path) = speech_terminal_fixture();
            let caption = {
                let mut chat = app.world_mut().resource_mut::<ChatState>();
                chat.obs_captions.set_timing(crate::obs_captions::CaptionTiming::PlaybackStart);
                let id = crate::obs_captions::PlaybackId::from_clock(&chat.speech_playback_elapsed_ms);
                chat.obs_captions.prepare_ai(id, "same poll fixture");
                chat.speech_playback_elapsed_ms.store(elapsed, Ordering::Relaxed);
                chat.obs_captions.path().unwrap().to_owned()
            };
            tx.send(Ok(())).unwrap();
            app.update();
            assert_eq!(std::fs::read_to_string(&caption).unwrap().contains("fixture"), elapsed > 0);
            drop(app);
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_terminal_short_output_logs_once_and_keeps_no_output_unobserved() {
        for micros in [0, 250, 3_000, 20_000] {
            let (mut app, tx, path) = speech_terminal_fixture();
            let expected = audio_output::observed_clock_ms(Duration::from_micros(micros));
            assert_eq!(expected, if micros == 0 { 0 } else { (micros / 1000).max(1) as u32 });
            app.world().resource::<ChatState>().speech_playback_elapsed_ms.store(expected, Ordering::Relaxed);
            tx.send(Ok(())).unwrap();
            app.update();
            app.update();
            let events = &app.world().resource::<AppEventCapture>().0;
            let terminal = events.iter().filter(|e| matches!(e.event, "playback_completed" | "speech_output_unobserved")).collect::<Vec<_>>();
            assert_eq!(terminal.len(), 1);
            assert_eq!(terminal[0].event, if micros == 0 { "speech_output_unobserved" } else { "playback_completed" });
            assert_eq!(terminal[0].details["output_callback_observed"], micros > 0);
            assert_eq!(terminal[0].details["speaker_or_obs_verified"], false);
            assert_eq!(events.iter().filter(|e| e.event == "playback_started").count(), usize::from(micros > 0));
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.studio.last_speech_category(), Some(if micros == 0 { "output_unobserved" } else { "completed" }));
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_terminal_failure_warns_only_if_output_may_already_have_played() {
        for (heard, implicit_stop, disconnected) in [
            (false, false, false), (true, true, false), (true, false, true),
        ] {
            let (mut app, tx, path) = speech_terminal_fixture();
            {
                let mut state = app.world_mut().resource_mut::<ChatState>();
                state.draft = "next fixture".into();
                state.speech_playback_elapsed_ms.store(u32::from(heard) * 3, Ordering::Relaxed);
                if implicit_stop {
                    // The failing Realtime player can cancel its sibling
                    // before the UI ever sees a playback-start frame.
                    state.speech_cancel.as_mut().unwrap().store(true, Ordering::Release);
                }
            }
            if disconnected { drop(tx); }
            else { tx.send(Err(SpeechFailure::Failed("fixture failure".into()))).unwrap(); }
            app.update();
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.status.contains("重複"), heard);
            assert!(!state.status.contains("fixture failure"));
            assert!(state.speech_pending.is_none());
            assert!(can_submit_draft(state, false));
            assert!(!fs::read_to_string(state.obs_captions.path().unwrap()).unwrap().contains("fixture"));
            let events = &app.world().resource::<AppEventCapture>().0;
            assert!(!events.iter().any(|e| e.event == "playback_completed"));
            assert_eq!(events.iter().filter(|e| matches!(e.event, "speech_pipeline_failed" | "worker_disconnected")).count(), 1);
            fs::remove_dir_all(path).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_terminal_realtime_receipt_matches_only_the_current_utterance() {
        use crate::{TtsRoute, realtime_stop_status};
        use crate::tts_failure::RemoteStop;
        let (mut app, first, path) = speech_terminal_fixture();
        for (result_sender, receipt) in {
            let (second, rx) = mpsc::channel();
            let mut all = Vec::new();
            all.push((first, Some(RemoteStop::Acknowledged), None));
            all.push((second, Some(RemoteStop::Sent), Some(rx)));
            all
        }.into_iter().map(|(tx, receipt, rx)| ((tx, rx), receipt)) {
            let (tx, rx) = result_sender;
            {
                let mut state = app.world_mut().resource_mut::<ChatState>();
                if let Some(rx) = rx { state.speech_pending = Some(Mutex::new(rx)); }
                state.speech_route = Some(TtsRoute::OpenAiRealtime);
            }
            let before = app.world().resource::<AppEventCapture>().0.len();
            tx.send(Err(SpeechFailure::Cancelled(receipt))).unwrap();
            app.update();
            let state = app.world().resource::<ChatState>();
            assert_eq!(state.status, realtime_stop_status::message(receipt));
            assert!(!state.status.contains("課金停止"));
            let emitted = &app.world().resource::<AppEventCapture>().0[before..];
            assert_eq!(emitted.iter().filter(|event| event.event == "speech_cancelled").count(), 1);
            let record = emitted.iter().find(|event| event.event == "speech_cancelled").unwrap();
            assert_eq!(record.details["realtime_stop"], receipt.unwrap().code());
            assert_eq!(record.details["backend_route_id"], "openai_realtime");
        }
        fs::remove_dir_all(path).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_terminal_pending_stop_keeps_next_output_blocked_until_reply() {
        let (mut app, tx, path) = speech_terminal_fixture();
        {
            let mut state = app.world_mut().resource_mut::<ChatState>();
            state.draft = "next fixture".to_owned();
            assert!(request_speech_cancel(&mut state, "fixture_stop"));
            assert!(!can_submit_draft(&state, false));
            assert!(!can_start_voice_diagnostic(&state, false));
        }
        app.update();
        assert!(app.world().resource::<ChatState>().speech_pending.is_some());
        tx.send(Err(SpeechFailure::Cancelled(None))).unwrap();
        app.update();
        let state = app.world().resource::<ChatState>();
        assert!(state.speech_pending.is_none());
        assert!(can_submit_draft(state, false));
        assert!(can_start_voice_diagnostic(state, false));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn production_tts_monitor_clears_disconnected_worker() {
        let (sender, receiver) = mpsc::channel::<Result<(), SpeechFailure>>();
        drop(sender);
        let mut app = App::new();
        app.add_message::<AppEvent>()
            .insert_resource(ChatState {
                speech_pending: Some(Mutex::new(receiver)),
                speech_backend: Some(TtsBackend::MacOs),
                speech_started_at: Some(Instant::now()),
                ..ChatState::default()
            })
            .add_systems(Update, monitor_speech);

        app.update();
        let state = app.world().resource::<ChatState>();
        assert_eq!(state.status, "音声合成処理が予期せず終了しました。");
        assert!(state.speech_pending.is_none());
        assert!(state.speech_backend.is_none());
        assert!(state.last_speech_latency_ms.is_some());
    }

    #[test]
    fn runtime_debug_report_includes_metrics_but_omits_chat_and_avatar_paths() {
        let mut chat = ChatState::default();
        chat.messages.push(ChatMessage {
            requested_model: None,
            role: "user",
            text: "private conversation fixture".to_owned(),
        });
        chat.last_stt_latency_ms = Some(89);
        chat.last_llm_latency_ms = Some(123);
        chat.last_speech_latency_ms = Some(456);
        let mut avatar = AvatarState::default();
        avatar.path = Some("/private/user/secret.vrm".into());
        avatar.spring_root_count = 3;
        avatar.spring_joint_count = 12;
        let telemetry = StudioTelemetry {
            fps: Some(59.5),
            frame_time_ms: Some(16.8),
            background_execution_active: true,
            ..StudioTelemetry::default()
        };

        let runtime_debug = runtime_debug_snapshot(&telemetry, &chat, &avatar);
        let observations = ResourceSafetySnapshot::default();
        let directory_inventory = DirectoryInventory::default();
        let report_directory = std::env::temp_dir().join(format!(
            "aivtuber-incident-report-test-{}-{}",
            std::process::id(),
            runtime_debug.captured_at_unix_ms
        ));
        assert!(!report_directory.exists());
        let report_outcome = write_resource_incident_report_in_directory(
            &report_directory,
            &observations,
            &runtime_debug,
            None,
            &directory_inventory,
        )
        .unwrap();
        assert!(report_outcome.cleanup_warning.is_none());
        let report_path = report_outcome.path;
        let report_bytes = std::fs::read(&report_path).unwrap();
        let report: Value = serde_json::from_slice(&report_bytes).unwrap();
        let report_text = String::from_utf8(report_bytes).unwrap();
        assert_eq!(report["report_version"], 11);
        assert_eq!(report["runtime_debug"]["fps"], 59.5);
        assert_eq!(report["runtime_debug"]["background_execution_active"], true);
        assert_eq!(report["runtime_debug"]["stt_latency_ms"], 89);
        assert_eq!(report["runtime_debug"]["llm_latency_ms"], 123);
        assert_eq!(report["runtime_debug"]["tts_latency_ms"], 456);
        assert_eq!(report["runtime_debug"]["vrm_spring_joint_count"], 12);
        assert!(!report_text.contains("private conversation fixture"));
        assert!(!report_text.contains("/private/user/secret.vrm"));
        std::fs::remove_dir_all(report_directory).unwrap();
    }

    #[test]
    fn production_chest_motion_is_rest_relative_and_speech_suppresses_hip_shift() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_message::<AppEvent>()
            .init_resource::<ChatState>()
            .init_resource::<AvatarState>()
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
                250,
            )))
            .add_systems(Update, update_idle_breathing);

        let mut settings = AppSettings::default();
        settings.idle_breathing_strength = 1.0;
        settings.idle_breathing_frequency_hz = 0.25;
        settings.idle_heartbeat_enabled = true;
        settings.idle_heartbeat_strength = 1.0;
        settings.idle_heartbeat_bpm = 60.0;
        settings.idle_weight_shift_strength = 1.0;
        app.insert_resource(settings);

        let root = app
            .world_mut()
            .spawn((
                VrmPath::new("harness-fixture.vrm"),
                Transform::IDENTITY,
                GlobalTransform::IDENTITY,
            ))
            .id();
        let chest_rest = Transform::from_xyz(0.0, 1.2, 0.15);
        let chest = app
            .world_mut()
            .spawn((
                VrmBone::from("chest"),
                RestTransform(chest_rest),
                chest_rest,
                ChildOf(root),
            ))
            .id();
        let hips_rest = Transform::from_xyz(0.02, 0.9, 0.0);
        let hips = app
            .world_mut()
            .spawn((
                VrmBone::from("hips"),
                RestTransform(hips_rest),
                hips_rest,
                ChildOf(root),
            ))
            .id();
        {
            let mut avatar = app.world_mut().resource_mut::<AvatarState>();
            avatar.path = Some("harness-fixture.vrm".into());
            avatar.entities.push(root);
        }
        let (_sender, receiver) = mpsc::channel();
        {
            let mut chat = app.world_mut().resource_mut::<ChatState>();
            chat.speech_pending = Some(std::sync::Mutex::new(receiver));
            // A pending TTS worker is still Thinking. Advance the output clock
            // to model the actual Talking state that suppresses hip fidgeting.
            chat.speech_playback_elapsed_ms
                .store(1, std::sync::atomic::Ordering::Relaxed);
        }

        app.update();
        app.update();

        let elapsed = app.world().resource::<Time>().elapsed_secs();
        let phase = elapsed * 0.25 * std::f32::consts::TAU;
        let expected_breath_y = chest_rest.translation.y + phase.sin() * 0.01;
        let expected_heartbeat_z =
            chest_rest.translation.z + heartbeat_pulse_weight(elapsed, 60.0) * 0.0035;
        let chest_transform = app.world().get::<Transform>(chest).unwrap();
        assert!(
            (chest_transform.translation.y - expected_breath_y).abs() < 1e-6,
            "chest y was {}, expected {} at elapsed={elapsed}",
            chest_transform.translation.y,
            expected_breath_y
        );
        assert!(
            (chest_transform.translation.z - expected_heartbeat_z).abs() < 1e-6,
            "chest z was {}, expected {} at elapsed={elapsed}",
            chest_transform.translation.z,
            expected_heartbeat_z
        );
        assert!((chest_transform.translation.x - chest_rest.translation.x).abs() < 1e-6);

        let hips_transform = app.world().get::<Transform>(hips).unwrap();
        assert_eq!(hips_transform.translation, hips_rest.translation);
    }

    #[test]
    fn idle_blink_and_heartbeat_motion_functions_are_bounded_and_periodic() {
        let settings = AppSettings::default();
        let interval = f64::from(settings.idle_blink_interval_seconds);

        assert_eq!(idle_blink_weight(0.0, &settings), 0.0);
        assert_eq!(idle_blink_weight(0.18, &settings), 0.0);
        assert_eq!(idle_blink_weight(interval, &settings), 0.0);
        let blink_peak = idle_blink_weight(0.09, &settings);
        assert!((blink_peak - settings.idle_blink_strength).abs() < 1e-6);
        assert!((0.0..=1.0).contains(&blink_peak));
        assert_eq!(
            idle_blink_weight(interval + 0.09, &settings),
            blink_peak,
            "blink pulse should repeat at the configured interval"
        );

        let heartbeat_period = 60.0 / settings.idle_heartbeat_bpm;
        let heartbeat_samples = (0..=100)
            .map(|step| {
                heartbeat_pulse_weight(
                    step as f32 * heartbeat_period / 100.0,
                    settings.idle_heartbeat_bpm,
                )
            })
            .collect::<Vec<_>>();
        assert!(
            heartbeat_samples
                .iter()
                .all(|weight| (0.0..=1.0).contains(weight))
        );
        assert!(heartbeat_samples.iter().any(|weight| *weight > 0.9));
        let pulse = heartbeat_pulse_weight(0.08 * heartbeat_period, settings.idle_heartbeat_bpm);
        let pulse_after_one_beat = heartbeat_pulse_weight(
            0.08 * heartbeat_period + heartbeat_period,
            settings.idle_heartbeat_bpm,
        );
        assert!((pulse - pulse_after_one_beat).abs() < 1e-5);
    }

    #[test]
    fn spring_bone_only_uses_moderate_cadence_and_speech_stays_realtime() {
        let chat = ChatState::default();
        let mut avatar = AvatarState::default();
        avatar.path = Some("harness-fixture.vrm".into());
        avatar.spring_joint_count = 3;
        let mut settings = AppSettings::default();
        // Isolate spring-bone scheduling from the default idle breathing and
        // other procedural motion features in this regression fixture.
        settings.motion_amplitude_percent = 0;

        assert!(avatar_animation_active(&chat, &avatar, &settings, 1.0));
        assert_eq!(
            avatar_animation_reason(&chat, &avatar, &settings, 1.0),
            "Spring Bone"
        );
        assert_eq!(
            frame_pacing_status(true, true, "Spring Bone", 30, 20),
            ("前面・Spring Bone", 34)
        );
        assert_eq!(
            frame_pacing_status(false, true, "Spring Bone", 30, 20),
            ("背面・Spring Bone", 50)
        );
        assert_eq!(
            frame_pacing_status(true, true, "発話", 30, 20),
            ("前面・動作中", 16)
        );
        assert_eq!(
            frame_pacing_status(false, true, "発話", 30, 20),
            ("背面・動作中", 33)
        );

        avatar.spring_joint_count = 0;
        assert!(!avatar_animation_active(&chat, &avatar, &settings, 1.0));
        assert_eq!(
            avatar_animation_reason(&chat, &avatar, &settings, 1.0),
            "静止"
        );
        assert_eq!(
            frame_pacing_status(true, false, "静止", 30, 20),
            ("前面・アイドル", 100)
        );
        assert_eq!(
            frame_pacing_status(false, false, "静止", 30, 20),
            ("背面・アイドル", 200)
        );
    }

    #[test]
    fn background_activity_is_requested_while_setting_is_enabled() {
        assert!(should_request_background_activity(true));
        assert!(!should_request_background_activity(false));
    }
}

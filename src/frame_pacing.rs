use std::time::Duration;

use bevy::prelude::{MessageWriter, NonSendMut, Query, Res, ResMut, Single, Time, Window, With};
use bevy::window::PrimaryWindow;
use bevy::time::Real;
use bevy_vrm1::prelude::SpringUpdateCount;
use bevy::winit::{UpdateMode, WinitSettings};

use super::avatar_motion::avatar_animation_reason;
use super::{
    AppEvent, AppSettings, AvatarState, BackgroundExecutionState, ChatState, StudioTelemetry,
};

#[derive(Default)]
pub(super) struct LoadRelief {
    level: u8,
    consecutive_low: u8,
    consecutive_recovered: u8,
}
impl LoadRelief {
    pub(super) fn level(&self) -> u8 { self.level }
    pub(super) fn sample(&mut self, cast: Option<usize>, fps: Option<f64>) {
        let fps = fps.filter(|value| value.is_finite() && *value > 0.0);
        let low = cast.is_some_and(|n| n >= 3) && fps.is_some_and(|value| value < 27.0);
        let recovered = cast.is_some_and(|n| n < 3) || fps.is_some_and(|value| value >= 34.0);
        self.consecutive_low = if low {self.consecutive_low.saturating_add(1)} else {0};
        self.consecutive_recovered = if recovered {self.consecutive_recovered.saturating_add(1)} else {0};
        if self.consecutive_low >= 4 {
            self.level = self.level.saturating_add(1).min(3);
            self.consecutive_low = 0;
        } else if self.consecutive_recovered >= 8 {
            self.level = self.level.saturating_sub(1);
            self.consecutive_recovered = 0;
        }
    }
}

fn relief_cadence(hz: u32, level: u8, reason: &str, floor: u32) -> u32 {
    if level > 0 && matches!(reason, "Spring Bone" | "待機モーション") {
        hz.saturating_sub(4 * u32::from(level)).max(floor)
    } else { hz }
}

#[derive(Default)]
pub(super) struct SpringRateMeter {
    origin: Option<(f64,u64)>,
    observed: Option<f64>,
}
impl SpringRateMeter {
    fn observe(&mut self, now: f64, count: u64) -> Option<f64> {
        if let Some((start,previous)) = self.origin {
            let seconds = now - start;
            if !(0.0..=3.0).contains(&seconds) || count < previous {
                self.origin = Some((now,count));
                self.observed = None;
            } else if seconds >= 1.0 {
                self.origin = Some((now,count));
                self.observed = (count > previous).then(|| (count - previous) as f64 / seconds);
            }
        } else {
            self.origin = Some((now,count));
        }
        self.observed
    }
}

pub(super) fn sample_spring_updates(
    time: Res<Time<Real>>, count: Option<Res<SpringUpdateCount>>, mut telemetry: ResMut<StudioTelemetry>,
) {
    telemetry.spring_observed_update_hz = count.and_then(|count|
        telemetry.spring_rate_meter.observe(time.elapsed_secs_f64(),count.0));
}

pub(super) fn spring_cadence_labels(front: u32, background: u32, observed: Option<f64>) -> (String,String) {
    let configured = if front == 0 || background == 0 { "—".to_owned() } else { format!("{front} / {background} Hz") };
    let measured = observed.filter(|value| value.is_finite() && *value > 0.0)
        .map_or_else(|| "—".to_owned(), |value| format!("{value:.1} Hz"));
    (configured,measured)
}

#[test]
fn v0488_relief_stable_at_boundary_and_recovers_in_steps() {
    let mut relief = LoadRelief::default();
    for n in 0..60 {
        relief.sample(Some(3),Some(if n % 2 == 0 {29.9} else {30.1}));
        assert_eq!(relief.level(),0);
    }
    for n in 0..12 {
        relief.sample(Some(3),Some(22.0));
        assert_eq!(relief.level(),((n+1)/4).min(3));
    }
    for n in 0..24 {
        relief.sample(Some(3),Some(42.0));
        assert_eq!(relief.level(),3 - (n+1)/8);
    }
    assert_eq!(relief_cadence(30,3,"発話",15),30);
    assert_eq!(relief_cadence(30,3,"Spring Bone",15),18);
}

#[test]
fn v0489_configured_thirty_and_observed_twenty_are_different_labels() {
    let mut meter = SpringRateMeter::default();
    assert_eq!(meter.observe(0.0,0),None);
    assert_eq!(meter.observe(0.9,18),None);
    let observed = meter.observe(1.0,20);
    assert_eq!(spring_cadence_labels(30,20,observed),("30 / 20 Hz".into(),"20.0 Hz".into()));
    assert_eq!(spring_cadence_labels(30,20,meter.observe(2.0,20)).1,"—");
}

/// Keep speech and authored motion responsive while bounding idle update work.
pub(crate) fn normalize_spring_bone_refresh_hz(hz: u32) -> u32 {
    hz.clamp(15, 60)
}

pub(crate) fn normalize_spring_bone_background_refresh_hz(hz: u32) -> u32 {
    hz.clamp(10, 60)
}

pub(crate) fn normalize_vmc_output_rate_hz(hz: u32) -> u32 {
    hz.clamp(1, 30)
}

pub(crate) fn frame_pacing_status(
    focused: bool,
    animation_active: bool,
    animation_reason: &str,
    spring_bone_refresh_hz: u32,
    spring_bone_background_refresh_hz: u32,
) -> (&'static str, u64) {
    let spring_bone_refresh_hz = normalize_spring_bone_refresh_hz(spring_bone_refresh_hz);
    let spring_bone_background_refresh_hz =
        normalize_spring_bone_background_refresh_hz(spring_bone_background_refresh_hz);
    let foreground_spring_interval_ms =
        (1000_u64 + u64::from(spring_bone_refresh_hz) - 1) / u64::from(spring_bone_refresh_hz);
    let background_spring_interval_ms = (1000_u64 + u64::from(spring_bone_background_refresh_hz)
        - 1)
        / u64::from(spring_bone_background_refresh_hz);
    match (focused, animation_active, animation_reason) {
        (true, true, "Spring Bone") => ("前面・Spring Bone", foreground_spring_interval_ms),
        (false, true, "Spring Bone") => ("背面・Spring Bone", background_spring_interval_ms),
        (true, true, "待機モーション") => {
            ("前面・待機モーション", foreground_spring_interval_ms)
        }
        (false, true, "待機モーション") => {
            ("背面・待機モーション", background_spring_interval_ms)
        }
        (true, true, _) => ("前面・動作中", 16),
        (false, true, _) => ("背面・動作中", 33),
        (true, false, _) => ("前面・アイドル", 100),
        (false, false, _) => ("背面・アイドル", 200),
    }
}

pub(super) const LIVE_OUTPUT_MAX_UPDATE_MS: u64 = 33;

#[derive(bevy::prelude::Resource, Default)]
pub(super) struct OutputCadenceOverride {
    pub(super) obs_confirmed_active: bool,
}

fn background_output_interval(normal_ms: u64, output_active: bool) -> u64 {
    if output_active { normal_ms.min(LIVE_OUTPUT_MAX_UPDATE_MS) } else { normal_ms }
}

#[test]
fn v0490_background_keeps_active_output_cadence_but_resets_when_stopped() {
    let idle = frame_pacing_status(false,false,"静止",30,20).1;
    assert_eq!(idle,200);
    assert_eq!(background_output_interval(idle,true),33);
    assert_eq!(background_output_interval(16,true),16);
    assert_eq!(background_output_interval(idle,false),200);
    let configured_only = super::avatar_recording::AvatarRecording::default();
    assert!(!configured_only.stage_output_active());
    assert!(!OutputCadenceOverride::default().obs_confirmed_active);
}

pub(crate) fn should_request_background_activity(enabled: bool) -> bool {
    enabled
}

pub(crate) fn reactive_tick(wait: Duration) -> UpdateMode {
    UpdateMode::Reactive {
        wait,
        react_to_device_events: false,
        react_to_user_events: false,
        react_to_window_events: false,
    }
}

/// Keep speech and authored VRMA motion responsive while giving idle Spring
/// Bone simulation a lower, still regular update cadence.
pub(super) fn update_frame_pacing(
    state: Res<ChatState>,
    avatar: Res<AvatarState>,
    app_settings: Res<AppSettings>,
    stage: Res<super::cast_stage::Stage>,
    output_hint: Res<OutputCadenceOverride>,
    recording: Res<super::avatar_recording::AvatarRecording>,
    #[cfg(all(target_os = "macos", feature = "syphon"))]
    syphon: Option<Res<super::syphon_output::SyphonOutputControl>>,
    time: Res<Time>,
    primary_window: Single<&Window, With<PrimaryWindow>>,
    app_windows: Query<&Window>,
    mut telemetry: ResMut<StudioTelemetry>,
    mut background_execution: NonSendMut<BackgroundExecutionState>,
    mut events: MessageWriter<AppEvent>,
    mut settings: ResMut<WinitSettings>,
) {
    let animation_reason =
        avatar_animation_reason(&state, &avatar, &app_settings, time.elapsed_secs_f64());
    // An opted-in VMC sender needs fresh avatar transforms even while idle.
    let animation_active = animation_reason != "静止" || app_settings.vmc_output_enabled;
    let spring_bone_refresh_hz =
        normalize_spring_bone_refresh_hz(app_settings.spring_bone_refresh_hz);
    let spring_bone_background_refresh_hz =
        normalize_spring_bone_background_refresh_hz(app_settings.spring_bone_background_refresh_hz);
    let level = stage.load_relief_level();
    let focused_interval = frame_pacing_status(
        true,
        animation_active,
        animation_reason,
        relief_cadence(spring_bone_refresh_hz,level,animation_reason,15),
        spring_bone_background_refresh_hz,
    )
    .1;
    let unfocused_interval = frame_pacing_status(
        false,
        animation_active,
        animation_reason,
        spring_bone_refresh_hz,
        relief_cadence(spring_bone_background_refresh_hz,level,animation_reason,10),
    )
    .1;
    let mut output_active = output_hint.obs_confirmed_active || recording.stage_output_active();
    #[cfg(all(target_os = "macos", feature = "syphon"))]
    { output_active |= syphon.is_some_and(|syphon| syphon.stage_output_active()); }
    let unfocused_interval = background_output_interval(unfocused_interval,output_active);
    let primary_focused = primary_window.focused;
    let app_focused = app_windows.iter().any(|window| window.focused);
    background_execution.set_active(should_request_background_activity(
        app_settings.background_execution_when_unfocused,
    ));
    telemetry.background_execution_active = background_execution.active;
    if telemetry.last_app_focused != Some(app_focused) {
        let event_name = if telemetry.last_app_focused.is_some() {
            "window_focus_changed"
        } else {
            "window_focus_observed"
        };
        let (_, interval_ms) = frame_pacing_status(
            app_focused,
            animation_active,
            animation_reason,
            spring_bone_refresh_hz,
            spring_bone_background_refresh_hz,
        );
        events.write(AppEvent::new(
            "info",
            "runtime",
            event_name,
            serde_json::json!({
                "focused": app_focused,
                "app_focused": app_focused,
                "primary_window_focused": primary_focused,
                "animation_active": animation_active,
                "animation_reason": animation_reason,
                "frame_interval_ms": interval_ms,
                "background_activity_enabled": background_execution.active,
            }),
            if app_focused {
                "vomoraのいずれかのウィンドウが前面になりました"
            } else {
                "vomoraの全ウィンドウが背面になりました"
            },
        ));
        telemetry.last_app_focused = Some(app_focused);
    }
    const BACKGROUND_UPDATE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
    if app_focused || !background_execution.active {
        telemetry.next_background_heartbeat_at = None;
    } else {
        let now = std::time::Instant::now();
        match telemetry.next_background_heartbeat_at {
            Some(next) if now >= next => {
                events.write(AppEvent::new(
                    "info",
                    "runtime",
                    "background_update_heartbeat",
                    serde_json::json!({
                        "app_focused": false,
                        "background_activity_enabled": true,
                        "animation_active": animation_active,
                        "animation_reason": animation_reason,
                        "frame_interval_ms": unfocused_interval,
                        "spring_bone_refresh_hz": spring_bone_refresh_hz,
                        "spring_bone_background_refresh_hz": spring_bone_background_refresh_hz,
                    }),
                    "vomoraのバックグラウンド更新ループが継続しています",
                ));
                telemetry.next_background_heartbeat_at =
                    Some(now + BACKGROUND_UPDATE_HEARTBEAT_INTERVAL);
            }
            None => {
                telemetry.next_background_heartbeat_at =
                    Some(now + BACKGROUND_UPDATE_HEARTBEAT_INTERVAL);
            }
            Some(_) => {}
        }
    }
    telemetry.background_output_cadence_ms = (!app_focused && output_active).then_some(unfocused_interval);
    telemetry.window_focused = primary_focused;
    telemetry.app_focused = app_focused;
    telemetry.animation_active = animation_active;
    telemetry.animation_reason = animation_reason;
    telemetry.spring_bone_refresh_hz = spring_bone_refresh_hz;
    telemetry.spring_bone_background_refresh_hz = spring_bone_background_refresh_hz;
    let focused_mode = reactive_tick(Duration::from_millis(focused_interval));
    // Winit chooses the unfocused mode when the primary Stage loses focus.
    // Keep the full app responsive while an auxiliary Studio window is focused
    // by assigning the foreground cadence to both modes.
    let unfocused_mode = reactive_tick(Duration::from_millis(if app_focused {
        focused_interval
    } else {
        unfocused_interval
    }));
    if settings.focused_mode != focused_mode || settings.unfocused_mode != unfocused_mode {
        settings.focused_mode = focused_mode;
        settings.unfocused_mode = unfocused_mode;
    }
}

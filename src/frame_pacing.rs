use std::time::Duration;

use bevy::prelude::{MessageWriter, NonSendMut, Query, Res, ResMut, Single, Time, Window, With};
use bevy::window::PrimaryWindow;
use bevy::winit::{UpdateMode, WinitSettings};

use super::avatar_motion::avatar_animation_reason;
use super::{
    AppEvent, AppSettings, AvatarState, BackgroundExecutionState, ChatState, StudioTelemetry,
};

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
    let focused_interval = frame_pacing_status(
        true,
        animation_active,
        animation_reason,
        spring_bone_refresh_hz,
        spring_bone_background_refresh_hz,
    )
    .1;
    let unfocused_interval = frame_pacing_status(
        false,
        animation_active,
        animation_reason,
        spring_bone_refresh_hz,
        spring_bone_background_refresh_hz,
    )
    .1;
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
                "AIVTuberのいずれかのウィンドウが前面になりました"
            } else {
                "AIVTuberの全ウィンドウが背面になりました"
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
                    "AIVTuberのバックグラウンド更新ループが継続しています",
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

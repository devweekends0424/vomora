use std::collections::HashMap;

use bevy::input::mouse::MouseMotion;
use bevy::prelude::*;

use super::{
    AppEvent, AppSettings, AvatarMotionState, AvatarState, ChatState, RestGlobalTransform,
    RestTransform, VrmBone, VrmPath, avatar_motion_state, motion_preview_active,
};

#[cfg(test)]
pub(super) fn avatar_animation_active(
    state: &ChatState,
    avatar: &AvatarState,
    settings: &AppSettings,
    elapsed_seconds: f64,
) -> bool {
    avatar_animation_reason(state, avatar, settings, elapsed_seconds) != "静止"
}

pub(super) fn avatar_animation_reason(
    state: &ChatState,
    avatar: &AvatarState,
    settings: &AppSettings,
    elapsed_seconds: f64,
) -> &'static str {
    if state.speech_pending.is_some() {
        "発話"
    } else if avatar.vrma_entity.is_some() {
        "VRMA"
    } else if avatar.spring_joint_count > 0 {
        "Spring Bone"
    } else if idle_motion_active(state, avatar, settings) {
        "待機モーション"
    } else if avatar.path.is_some() && idle_blink_weight(elapsed_seconds, settings) > 0.0 {
        "まばたき"
    } else {
        "静止"
    }
}

pub(super) fn idle_motion_active(
    state: &ChatState,
    avatar: &AvatarState,
    settings: &AppSettings,
) -> bool {
    if avatar.path.is_none() || settings.motion_amplitude_percent.min(100) == 0 {
        return false;
    }

    let motion_state = avatar_motion_state(state, avatar);
    if motion_state == AvatarMotionState::ExternalAnimation {
        return false;
    }

    if avatar.sigh_started_at.is_some() {
        return true;
    }

    let chest_motion_active = avatar.chest_bone_available
        && ((settings.idle_breathing_enabled && settings.idle_breathing_strength > 0.0)
            || (settings.idle_heartbeat_enabled && settings.idle_heartbeat_strength > 0.0));
    let blink_motion_active = settings.idle_blink_enabled && settings.idle_blink_strength > 0.0;
    let gaze_motion_active = settings.idle_gaze_strength > 0.0
        && matches!(
            motion_state,
            AvatarMotionState::Idle | AvatarMotionState::Listening | AvatarMotionState::Thinking
        );
    let weight_shift_active = settings.idle_weight_shift_strength > 0.0
        && matches!(
            motion_state,
            AvatarMotionState::Idle | AvatarMotionState::Thinking
        );
    let shoulder_sway_active = avatar.chest_bone_available
        && settings.idle_shoulder_sway_strength > 0.0
        && matches!(
            motion_state,
            AvatarMotionState::Idle | AvatarMotionState::Thinking
        );

    chest_motion_active
        || blink_motion_active
        || gaze_motion_active
        || weight_shift_active
        || shoulder_sway_active
}

pub(super) fn continuous_avatar_motion_active(
    state: Res<ChatState>,
    avatar: Res<AvatarState>,
    app_settings: Res<AppSettings>,
    time: Res<Time>,
) -> bool {
    // Speech and authored VRMA playback need continuous redraws. Spring
    // Bone-only activity follows WinitSettings' selected foreground/background
    // cadence; including it here would bypass the configured pacing.
    matches!(
        avatar_animation_reason(&state, &avatar, &app_settings, time.elapsed_secs_f64()),
        "発話" | "VRMA"
    )
}

pub(super) fn idle_blink_weight(elapsed_seconds: f64, settings: &AppSettings) -> f32 {
    if !settings.idle_blink_enabled || settings.idle_blink_strength <= 0.0 {
        return 0.0;
    }
    let interval = f64::from(settings.idle_blink_interval_seconds.clamp(2.0, 12.0));
    let phase = elapsed_seconds.rem_euclid(interval);
    let duration = 0.18_f64;
    if phase >= duration {
        return 0.0;
    }
    let pulse = (std::f64::consts::PI * phase / duration).sin().powi(2);
    (pulse as f32) * settings.idle_blink_strength.clamp(0.0, 1.0)
}

/// A deterministic, bounded idle fidget with a randomized cooldown.
/// Each frequency-sized slot has a seeded chance to contain one short pulse;
/// adjacent slots cannot both fire. The pulse returns to the authored rest
/// translation, so it cannot accumulate drift across frames or sessions.
pub(super) fn idle_weight_shift_offset(
    elapsed_seconds: f64,
    strength: f32,
    frequency_hz: f32,
    activity_scale: f32,
) -> (f32, bool) {
    const MAX_OFFSET_METRES: f32 = 0.008;

    if !elapsed_seconds.is_finite()
        || !frequency_hz.is_finite()
        || strength <= 0.0
        || frequency_hz <= 0.0
        || activity_scale <= 0.0
    {
        return (0.0, false);
    }

    let segment_seconds = 1.0 / f64::from(frequency_hz.clamp(0.05, 0.5));
    let elapsed = elapsed_seconds.max(0.0);
    let segment = (elapsed / segment_seconds).floor() as u64;
    let phase_seconds = (elapsed / segment_seconds).fract() * segment_seconds;
    let seed = 0x9E37_79B9_7F4A_7C15_u64;
    let slot_random = |slot: u64| {
        signed_unit_from_seed(seed.wrapping_add(slot.wrapping_mul(0xD6E8_FEB8_6659_FD93)))
    };
    let fires = slot_random(segment) > 0.25
        && segment
            .checked_sub(1)
            .is_none_or(|previous| slot_random(previous) <= 0.25);
    if !fires {
        return (0.0, false);
    }

    let pulse_duration = (segment_seconds * 0.35).min(1.2);
    if phase_seconds >= pulse_duration {
        return (0.0, false);
    }
    let pulse_phase = phase_seconds / pulse_duration;
    let pulse = (std::f64::consts::PI * pulse_phase).sin().powi(2) as f32;
    let target = signed_unit_from_seed(seed ^ segment.wrapping_mul(0xA076_1D64_78BD_642F));

    (
        target
            * pulse
            * MAX_OFFSET_METRES
            * strength.clamp(0.0, 1.0)
            * activity_scale.clamp(0.0, 1.0),
        true,
    )
}

fn signed_unit_from_seed(mut value: u64) -> f32 {
    // SplitMix64 finalizer: inexpensive, deterministic, and dependency-free.
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^= value >> 31;
    let unit = (value >> 40) as f32 / ((1_u32 << 24) - 1) as f32;
    unit.mul_add(2.0, -1.0)
}

/// Compute a model-rest-relative shoulder pose that eases a flat T-pose arm
/// downward without raising an arm whose authored rest pose is already lower.
pub(super) fn relaxed_upper_arm_rotation(
    upper_arm_rest: GlobalTransform,
    lower_arm_rest: GlobalTransform,
    avatar_rotation: Quat,
    parent_rotation: Quat,
    strength: f32,
) -> Option<Quat> {
    const MAX_DOWN_ANGLE: f32 = 55.0_f32.to_radians();

    if !strength.is_finite() || strength <= 0.0 {
        return Some(parent_rotation.inverse() * upper_arm_rest.rotation());
    }
    let rest_direction_world =
        (lower_arm_rest.translation() - upper_arm_rest.translation()).try_normalize()?;
    let rest_direction_avatar = (avatar_rotation.inverse() * rest_direction_world).normalize();
    let horizontal =
        Vec3::new(rest_direction_avatar.x, 0.0, rest_direction_avatar.z).try_normalize()?;
    let authored_down_angle = (-rest_direction_avatar.y).clamp(-1.0, 1.0).asin();
    let relaxation = strength.clamp(0.0, 1.0);
    let additional_down_angle = (MAX_DOWN_ANGLE - authored_down_angle).max(0.0) * relaxation;
    if additional_down_angle <= f32::EPSILON {
        return Some(parent_rotation.inverse() * upper_arm_rest.rotation());
    }

    let target_down_angle = authored_down_angle + additional_down_angle;
    let target_direction_avatar =
        horizontal * target_down_angle.cos() - Vec3::Y * target_down_angle.sin();
    let target_direction_world = avatar_rotation * target_direction_avatar;
    let swing = Quat::from_rotation_arc(rest_direction_world, target_direction_world);
    let target_upper_arm_world = swing * upper_arm_rest.rotation();
    Some(parent_rotation.inverse() * target_upper_arm_world)
}

pub(super) fn heartbeat_pulse_weight(elapsed_seconds: f32, bpm: f32) -> f32 {
    let phase = (elapsed_seconds * bpm.clamp(40.0, 160.0) / 60.0).rem_euclid(1.0);
    let gaussian = |center: f32, width: f32| {
        let normalized = (phase - center) / width;
        (-0.5 * normalized * normalized).exp()
    };
    (gaussian(0.08, 0.035) + 0.68 * gaussian(0.25, 0.05)).clamp(0.0, 1.0)
}

pub(super) fn update_input_activity_level(
    keys: Res<ButtonInput<KeyCode>>,
    mut mouse_motion: MessageReader<MouseMotion>,
    time: Res<Time>,
    settings: Res<AppSettings>,
    mut avatar: ResMut<AvatarState>,
) {
    let keyboard_activity = settings.input_keyboard_motion_enabled
        && keys.get_just_pressed().any(|key| {
            !matches!(
                *key,
                KeyCode::ShiftLeft
                    | KeyCode::ShiftRight
                    | KeyCode::ControlLeft
                    | KeyCode::ControlRight
                    | KeyCode::AltLeft
                    | KeyCode::AltRight
                    | KeyCode::SuperLeft
                    | KeyCode::SuperRight
                    | KeyCode::CapsLock
                    | KeyCode::NumLock
                    | KeyCode::Escape
            )
        });
    let mouse_distance = if settings.input_mouse_motion_enabled {
        mouse_motion
            .read()
            .map(|event| event.delta.length())
            .filter(|distance| distance.is_finite())
            .sum::<f32>()
    } else {
        mouse_motion.clear();
        0.0
    };

    if settings.input_reactive_motion_percent == 0 || settings.motion_amplitude_percent == 0 {
        avatar.input_activity_level = 0.0;
        return;
    }

    // Keep only a short, bounded activity envelope. No key codes, pointer
    // coordinates, text, or event sequence is retained or written to logs.
    let keyboard_impulse = if keyboard_activity { 0.65 } else { 0.0 };
    let mouse_impulse = if mouse_distance >= 3.0 {
        (mouse_distance / 60.0).clamp(0.0, 1.0) * 0.55
    } else {
        0.0
    };
    let decay = (-time.delta_secs().clamp(0.0, 1.0) / 0.9).exp();
    avatar.input_activity_level = (avatar.input_activity_level * decay)
        .max(keyboard_impulse)
        .max(mouse_impulse)
        .clamp(0.0, 1.0);
}

pub(super) fn update_idle_breathing(
    time: Res<Time>,
    state: Res<ChatState>,
    mut avatar: ResMut<AvatarState>,
    settings: Res<AppSettings>,
    mut last_motion_log_seconds: Local<Option<f32>>,
    mut last_activity_state: Local<Option<AvatarMotionState>>,
    mut events: MessageWriter<AppEvent>,
    roots: Query<(Entity, &GlobalTransform), With<VrmPath>>,
    parents: Query<&ChildOf>,
    global_transforms: Query<&GlobalTransform>,
    mut bones: ParamSet<(
        Query<(Entity, &VrmBone, &RestGlobalTransform)>,
        Query<(Entity, &VrmBone, &RestTransform, &mut Transform)>,
    )>,
) {
    let activity_state = avatar_motion_state(&state, &avatar);
    avatar.idle_fidget_enabled = false;
    avatar.idle_fidget_pulse_active = false;
    avatar.idle_fidget_offset_mm = 0.0;
    if *last_activity_state != Some(activity_state) {
        let previous = last_activity_state.map(AvatarMotionState::label);
        events.write(AppEvent::new(
            "info",
            "motion",
            if previous.is_some() {
                "activity_changed"
            } else {
                "activity_state_initialized"
            },
            serde_json::json!({
                "from":previous,
                "to":activity_state.label(),
                "source":if motion_preview_active(&state, &avatar) {"preview"} else {"runtime"},
                "priority":"VRMA>TTS>LLM>STT>idle"
            }),
            if motion_preview_active(&state, &avatar) {
                "プレビューのアバターモーション状態が変化しました"
            } else {
                "アバターの会話モーション状態が変化しました"
            },
        ));
        *last_activity_state = Some(activity_state);
    }
    if activity_state == AvatarMotionState::ExternalAnimation {
        if avatar.sigh_started_at.take().is_some() {
            events.write(AppEvent::new(
                "warning",
                "motion",
                "sigh_cancelled",
                serde_json::json!({"reason":"vrma_started"}),
                "VRMA再生開始のためため息モーションを中断しました",
            ));
        }
        return;
    }
    let sigh_completed = avatar
        .sigh_started_at
        .is_some_and(|started| started.elapsed().as_secs_f32() >= 2.5);
    if sigh_completed {
        avatar.sigh_started_at = None;
        events.write(AppEvent::new(
            "info",
            "motion",
            "sigh_completed",
            serde_json::json!({"motion":"chest_exhale","duration_ms":2500}),
            "ため息モーションが終了しました",
        ));
    }
    if avatar.path.is_none() {
        if avatar.chest_bone_available {
            avatar.chest_bone_available = false;
        }
        return;
    }
    let Some((root, root_transform)) = roots
        .iter()
        .find(|(root, _)| avatar.entities.contains(root))
    else {
        return;
    };
    let mut rest_by_name = HashMap::<String, (Entity, GlobalTransform)>::new();
    {
        let rest_bones = bones.p0();
        for (entity, bone, rest_global) in &rest_bones {
            let mut ancestor = entity;
            let mut belongs_to_avatar = false;
            for _ in 0..128 {
                if ancestor == root {
                    belongs_to_avatar = true;
                    break;
                }
                let Ok(parent) = parents.get(ancestor) else {
                    break;
                };
                ancestor = parent.0;
            }
            if belongs_to_avatar {
                rest_by_name
                    .entry(bone.0.clone())
                    .or_insert((entity, rest_global.0));
            }
        }
    }
    let arm_relaxation = settings.idle_arm_relaxation_strength
        * (settings.motion_amplitude_percent.min(100) as f32 / 100.0);
    let mut arm_targets = HashMap::<Entity, Quat>::new();
    for side in ["left", "right"] {
        let upper_name = format!("{side}UpperArm");
        let lower_name = format!("{side}LowerArm");
        let (Some((upper_entity, upper_rest)), Some((_, lower_rest))) =
            (rest_by_name.get(&upper_name), rest_by_name.get(&lower_name))
        else {
            continue;
        };
        let Ok(parent) = parents.get(*upper_entity) else {
            continue;
        };
        let Ok(parent_global) = global_transforms.get(parent.0) else {
            continue;
        };
        if let Some(target) = relaxed_upper_arm_rotation(
            *upper_rest,
            *lower_rest,
            root_transform.rotation(),
            parent_global.rotation(),
            arm_relaxation,
        ) {
            arm_targets.insert(*upper_entity, target);
        }
    }
    let phase = time.elapsed_secs()
        * settings.idle_breathing_frequency_hz.clamp(0.08, 0.5)
        * std::f32::consts::TAU;
    let motion_scale = settings.motion_amplitude_percent.min(100) as f32 / 100.0;
    let input_motion_state_scale = match activity_state {
        AvatarMotionState::Idle => 1.0,
        AvatarMotionState::Thinking => 0.5,
        AvatarMotionState::Listening
        | AvatarMotionState::Talking
        | AvatarMotionState::ExternalAnimation => 0.0,
    };
    let input_motion_weight = avatar.input_activity_level
        * (settings.input_reactive_motion_percent.min(100) as f32 / 100.0)
        * motion_scale
        * input_motion_state_scale;
    let input_motion_phase = time.elapsed_secs() * std::f32::consts::TAU * 1.3;
    let input_hip_offset = input_motion_phase.sin() * 0.004 * input_motion_weight;
    let input_shoulder_angle =
        input_motion_phase.cos() * 0.8_f32.to_radians() * input_motion_weight;
    let amplitude = if settings.idle_breathing_enabled {
        phase.sin() * 0.01 * settings.idle_breathing_strength.clamp(0.0, 1.0) * motion_scale
    } else {
        0.0
    };
    let sigh_offset = avatar.sigh_started_at.map_or(0.0, |started| {
        let progress = (started.elapsed().as_secs_f32() / 2.5).clamp(0.0, 1.0);
        -0.02 * (std::f32::consts::PI * progress).sin().powi(2) * motion_scale
    });
    let combined_vertical_offset = (amplitude + sigh_offset).clamp(-0.02, 0.02);
    let heartbeat_offset = if settings.idle_heartbeat_enabled {
        heartbeat_pulse_weight(time.elapsed_secs(), settings.idle_heartbeat_bpm)
            * 0.0035
            * settings.idle_heartbeat_strength.clamp(0.0, 1.0)
            * motion_scale
    } else {
        0.0
    };
    let weight_shift_activity_scale = match activity_state {
        AvatarMotionState::Idle => 1.0,
        AvatarMotionState::Thinking => 0.35,
        AvatarMotionState::Listening
        | AvatarMotionState::Talking
        | AvatarMotionState::ExternalAnimation => 0.0,
    };
    let weight_shift_active = settings.idle_weight_shift_strength > 0.0
        && weight_shift_activity_scale > 0.0
        && motion_scale > 0.0;
    let (weight_shift_offset, weight_shift_pulse_active) = if weight_shift_active {
        idle_weight_shift_offset(
            f64::from(time.elapsed_secs()),
            settings.idle_weight_shift_strength * motion_scale,
            settings.idle_weight_shift_frequency_hz,
            weight_shift_activity_scale,
        )
    } else {
        (0.0, false)
    };
    avatar.idle_fidget_enabled = weight_shift_active;
    avatar.idle_fidget_pulse_active = weight_shift_pulse_active;
    avatar.idle_fidget_offset_mm = weight_shift_offset * 1000.0;

    let was_chest_bone_available = avatar.chest_bone_available;
    let mut chest_bone_available = false;
    let mut hips_bone_available = false;
    let mut mutable_bones = bones.p1();
    let rotation_blend = (time.delta_secs() * 8.0).clamp(0.0, 1.0);
    let shoulder_sway_activity_scale = match activity_state {
        AvatarMotionState::Idle => 1.0,
        AvatarMotionState::Thinking => 0.35,
        AvatarMotionState::Listening
        | AvatarMotionState::Talking
        | AvatarMotionState::ExternalAnimation => 0.0,
    };
    let shoulder_sway_angle = (time.elapsed_secs()
        * settings.idle_shoulder_sway_frequency_hz.clamp(0.05, 0.5)
        * std::f32::consts::TAU)
        .sin()
        * 2.0_f32.to_radians()
        * settings.idle_shoulder_sway_strength.clamp(0.0, 1.0)
        * motion_scale
        * shoulder_sway_activity_scale;
    for (entity, bone, rest, mut transform) in &mut mutable_bones {
        let is_upper_arm = bone.0 == "leftUpperArm" || bone.0 == "rightUpperArm";
        let is_chest = bone.0 == "chest";
        if !is_chest && bone.0 != "hips" && !is_upper_arm {
            continue;
        }
        let mut ancestor = entity;
        let mut belongs_to_avatar = false;
        for _ in 0..128 {
            if ancestor == root {
                belongs_to_avatar = true;
                break;
            }
            let Ok(parent) = parents.get(ancestor) else {
                break;
            };
            ancestor = parent.0;
        }
        if belongs_to_avatar {
            let mut desired = rest.0.translation;
            if is_chest {
                chest_bone_available = true;
                desired.y += combined_vertical_offset;
                desired.z += heartbeat_offset;
            } else if bone.0 == "hips" {
                hips_bone_available = true;
                desired.x += weight_shift_offset + input_hip_offset;
            }
            if transform.translation != desired {
                transform.translation = desired;
            }
            if let Some(target_rotation) = arm_targets.get(&entity) {
                transform.rotation = transform.rotation.slerp(*target_rotation, rotation_blend);
            } else if is_chest {
                let target_rotation = rest.0.rotation
                    * Quat::from_rotation_y(shoulder_sway_angle + input_shoulder_angle);
                transform.rotation = transform.rotation.slerp(target_rotation, rotation_blend);
            }
        }
    }
    if avatar.chest_bone_available != chest_bone_available {
        avatar.chest_bone_available = chest_bone_available;
    }
    if chest_bone_available && !was_chest_bone_available {
        events.write(AppEvent::new(
            "info",
            "motion",
            "chest_bone_detected",
            serde_json::json!({"bone":"chest","rest_transform_available":true}),
            "選択VRMの胸ボーンを検出しました",
        ));
    }
    let sigh_active = avatar.sigh_started_at.is_some();
    let log_interval_seconds = if sigh_active { 0.25 } else { 5.0 };
    if chest_bone_available
        && last_motion_log_seconds
            .is_none_or(|last| time.elapsed_secs() - last >= log_interval_seconds)
    {
        events.write(AppEvent::new(
            "debug",
            "motion",
            if sigh_active {
                "sigh_motion_sample"
            } else {
                "breathing_sample"
            },
            serde_json::json!({
                "bone":"chest",
                "activity_state":activity_state.label(),
                "activity_source":if motion_preview_active(&state, &avatar) {"preview"} else {"runtime"},
                "breathing_enabled":settings.idle_breathing_enabled,
                "frequency_hz":settings.idle_breathing_frequency_hz.clamp(0.08, 0.5),
                "strength":settings.idle_breathing_strength.clamp(0.0, 1.0),
                "breathing_offset_mm":amplitude * 1000.0,
                "sigh_offset_mm":sigh_offset * 1000.0,
                "heartbeat_enabled":settings.idle_heartbeat_enabled,
                "heartbeat_bpm":settings.idle_heartbeat_bpm.clamp(40.0, 160.0),
                "heartbeat_offset_mm":heartbeat_offset * 1000.0,
                "hips_bone_available":hips_bone_available,
                "weight_shift_active":weight_shift_active,
                "weight_shift_pulse_active":weight_shift_pulse_active,
                "weight_shift_activity_scale":weight_shift_activity_scale,
                "weight_shift_strength":settings.idle_weight_shift_strength.clamp(0.0, 1.0),
                "weight_shift_frequency_hz":settings.idle_weight_shift_frequency_hz.clamp(0.05, 0.5),
                "weight_shift_offset_mm":weight_shift_offset * 1000.0,
                "shoulder_sway_active":shoulder_sway_activity_scale > 0.0
                    && settings.idle_shoulder_sway_strength > 0.0,
                "shoulder_sway_strength":settings.idle_shoulder_sway_strength.clamp(0.0, 1.0),
                "shoulder_sway_frequency_hz":settings.idle_shoulder_sway_frequency_hz.clamp(0.05, 0.5),
                "shoulder_sway_angle_degrees":shoulder_sway_angle.to_degrees(),
                "combined_vertical_offset_mm":combined_vertical_offset * 1000.0,
                "combined_forward_offset_mm":heartbeat_offset * 1000.0,
                "source":"rest_transform"
            }),
            if sigh_active {
                "ため息中の胸ボーン変位を記録しました"
            } else {
                "胸ボーンの動作量を記録しました"
            },
        ));
        *last_motion_log_seconds = Some(time.elapsed_secs());
    }
}

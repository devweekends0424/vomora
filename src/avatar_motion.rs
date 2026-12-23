use std::collections::HashMap;

use bevy::input::mouse::MouseMotion;
use bevy::prelude::*;

use super::{
    AppEvent, AppSettings, AvatarMotionState, AvatarState, ChatState, RestGlobalTransform,
    RestTransform, VrmBone, VrmPath, avatar_motion_state, motion_preview_active,
    normalize_blink_interval,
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
    idle_blink_for_slot(elapsed_seconds, settings, 0)
}

pub(super) fn idle_blink_for_slot(elapsed_seconds: f64, settings: &AppSettings, slot: usize) -> f32 {
    if !elapsed_seconds.is_finite() || !settings.idle_blink_enabled
        || !settings.idle_blink_strength.is_finite() || settings.idle_blink_strength <= 0.0 {
        return 0.0;
    }
    let interval = f64::from(normalize_blink_interval(settings.idle_blink_interval_seconds));
    // Binary-reversed slot number gives early slots well-separated phases;
    // the phase never depends on who else is on stage or on the model asset.
    let slot_phase = f64::from((slot as u32).reverse_bits()) / 4_294_967_296.0;
    let phase = (elapsed_seconds + slot_phase * interval).rem_euclid(interval);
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
    model_height_metres: Option<f32>,
) -> (f32, bool) {
    const MAX_OFFSET_METRES: f32 = 0.008;

    if !elapsed_seconds.is_finite()
        || !frequency_hz.is_finite()
        || !strength.is_finite() || !activity_scale.is_finite()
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
            * MAX_OFFSET_METRES * weight_shift_height_scale(model_height_metres)
            * strength.clamp(0.0, 1.0)
            * activity_scale.clamp(0.0, 1.0),
        true,
    )
}

fn weight_shift_height_scale(height: Option<f32>) -> f32 {
    height.filter(|value| value.is_finite() && *value > 0.0)
        .map_or(1.0, |value| value.clamp(0.5, 2.5) / 1.5)
}

fn model_height_from_rest(
    rest_root: GlobalTransform, rest_bones: &HashMap<String, (Entity, GlobalTransform)>,
) -> Option<f32> {
    let root_inverse = rest_root.affine().inverse();
    let y = |name: &str| {
        let (_, bone) = rest_bones.get(name)?;
        let model_y = root_inverse.transform_point3(bone.translation()).y;
        model_y.is_finite().then_some(model_y)
    };
    let head = y("head")?;
    let floor = ["leftFoot","rightFoot","leftToes","rightToes"].into_iter()
        .filter_map(y).reduce(f32::min)?;
    let height = head - floor;
    (height > 0.0).then_some(height)
}

fn chest_breathing_offset(elapsed: f64, frequency: f32, strength: f32, motion_scale: f32) -> f32 {
    if !elapsed.is_finite() || !frequency.is_finite() || !strength.is_finite() || !motion_scale.is_finite() {
        return 0.0;
    }
    // Continuous stage clock: changes in speaking/idle state do not reset phase.
    let cycles = (elapsed * f64::from(frequency.clamp(0.08, 0.5))).rem_euclid(1.0);
    ((std::f64::consts::TAU * cycles).sin() as f32) * 0.01
        * strength.clamp(0.0, 1.0) * motion_scale.clamp(0.0, 1.0)
}

fn arm_rest_chain(
    rest_bones: &HashMap<String, (Entity, GlobalTransform)>, right: bool,
) -> Option<(Entity, GlobalTransform, GlobalTransform)> {
    let (upper, lower) = if right { ("rightUpperArm","rightLowerArm") }
        else { ("leftUpperArm","leftLowerArm") };
    let (entity, upper) = *rest_bones.get(upper)?;
    let (_, lower) = *rest_bones.get(lower)?;
    Some((entity, upper, lower))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OperatorArmPose { Rest, Raise }

#[derive(Resource, Default)]
pub(super) struct OperatorArmPreview {
    request: Option<(Entity, OperatorArmPose, std::time::Duration)>,
    applied: HashMap<Entity, (Quat, Quat)>,
}

impl OperatorArmPreview {
    pub(super) fn request(&mut self, root: Entity, pose: OperatorArmPose, now: std::time::Duration) {
        self.request = Some((root, pose, now + std::time::Duration::from_millis(1200)));
    }
    pub(super) fn cancel(&mut self) { self.request = None; }
    pub(super) fn active_at(&self, now: std::time::Duration) -> Option<(Entity, OperatorArmPose)> {
        self.request.filter(|(_,_,end)| now < *end).map(|(root,pose,_)| (root,pose))
    }
}

fn restore_preview_rotation(current: &mut Quat, original: Quat, applied: Quat) {
    // A newer owner (camera/VMC/animation) can already have written this bone.
    if current.abs_diff_eq(applied, 1e-5) { *current = original; }
}

fn operator_input_motion(weight: f32, phase: f32, manual_pose: bool) -> (f32,f32) {
    if manual_pose || !weight.is_finite() || !phase.is_finite() { return (0.0,0.0); }
    (phase.sin() * 0.004 * weight, phase.cos() * 0.8_f32.to_radians() * weight)
}

pub(super) fn apply_operator_arm_preview(
    time: Res<Time>, settings: Res<AppSettings>, stage: Res<super::cast_stage::Stage>,
    avatar: Res<AvatarState>, chat: Res<ChatState>, stream: Res<super::StreamView>,
    mut preview: ResMut<OperatorArmPreview>, search: super::ChildSearcher,
    mut joints: Query<(&RestGlobalTransform, &ChildOf, &mut Transform)>,
    globals: Query<&GlobalTransform>, roots: Query<(), With<super::Initialized>>,
) {
    let selected = stage.operator_arm_target(avatar.entities.last().copied());
    let live = super::vrma_rehearsal_blocked(&avatar, &chat, stream.0.hides_controls())
        || avatar.vrma_entity.is_some() || settings.vmc_bone_input_enabled || settings.camera_arm_tracking_enabled;
    let active = preview.active_at(time.elapsed()).filter(|(root, _)| !live && selected == Some(*root)
        && roots.contains(*root));
    if let Some((root, choice)) = active {
        let mut wanted = Vec::new();
        for (upper, lower) in [("leftUpperArm","leftLowerArm"),("rightUpperArm","rightLowerArm")] {
            let Some(upper) = search.find_by_bone_name(root,&VrmBone::from(upper)) else { continue; };
            let Some(lower) = search.find_by_bone_name(root,&VrmBone::from(lower)) else { continue; };
            let Ok((lower_rest, _, _)) = joints.get(lower) else { continue; };
            let Ok((upper_rest, parent, current)) = joints.get(upper) else { continue; };
            let (Ok(root_global), Ok(parent_global)) = (globals.get(root),globals.get(parent.0)) else { continue; };
            let target = match choice {
                OperatorArmPose::Rest => relaxed_upper_arm_rotation(
                    upper_rest.0, lower_rest.0, root_global.rotation(), parent_global.rotation(),
                    settings.idle_arm_relaxation_strength,
                ),
                OperatorArmPose::Raise => {
                    let direction = (lower_rest.0.translation() - upper_rest.0.translation()).try_normalize();
                    let up = root_global.rotation() * Vec3::Y;
                    direction.and_then(|direction| (direction + up * 0.85).try_normalize().map(|raised|
                        parent_global.rotation().inverse() * Quat::from_rotation_arc(direction,raised) * upper_rest.0.rotation()))
                }
            };
            if let Some(target) = target { wanted.push((upper,current.rotation,target)); }
        }
        for (entity, old, target) in wanted {
            if let Ok((_,_, mut transform)) = joints.get_mut(entity) {
                let entry = preview.applied.entry(entity).or_insert((old,target));
                if !old.abs_diff_eq(entry.1,1e-5) { entry.0 = old; }
                entry.1 = target;
                transform.rotation = target;
            }
        }
    } else {
        preview.cancel();
        for (entity,(original,applied)) in preview.applied.drain() {
            if let Ok((_,_,mut transform)) = joints.get_mut(entity) {
                restore_preview_rotation(&mut transform.rotation,original,applied);
            }
        }
    }
}

const HEARTBEAT_MAX_METRES: f32 = 0.0035;
fn heartbeat_displacement(elapsed: f32, bpm: f32, strength: f32, motion_scale: f32) -> f32 {
    if !strength.is_finite() || !motion_scale.is_finite() { return 0.0; }
    heartbeat_pulse_weight(elapsed,bpm) * HEARTBEAT_MAX_METRES
        * strength.clamp(0.0,1.0) * motion_scale.clamp(0.0,1.0)
}

pub(super) fn heartbeat_pulse_weight(elapsed_seconds: f32, bpm: f32) -> f32 {
    if !elapsed_seconds.is_finite() || !bpm.is_finite() || elapsed_seconds < 0.0 { return 0.0; }
    let phase = (f64::from(elapsed_seconds) * f64::from(bpm.clamp(40.0,160.0)) / 60.0)
        .rem_euclid(1.0) as f32;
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

#[derive(Resource, Default)]
pub(super) struct MotionLoadSamples {
    // Bounded CPU-duration samples for this pose-update function only.
    series: [std::collections::VecDeque<f64>;3],
}

impl MotionLoadSamples {
    fn push(&mut self, state: AvatarMotionState, ms: f64) {
        let index = match state {
            AvatarMotionState::Idle => 0,
            AvatarMotionState::Listening | AvatarMotionState::Thinking => 1,
            AvatarMotionState::Talking => 2,
            AvatarMotionState::ExternalAnimation => return,
        };
        if !ms.is_finite() || ms < 0.0 { return; }
        let samples = &mut self.series[index];
        if samples.len() == 120 { samples.pop_front(); }
        samples.push_back(ms);
    }

    pub(super) fn summary(&self, index: usize) -> Option<(usize,f64,f64)> {
        let series = self.series.get(index)?;
        if series.is_empty() { return None; }
        let mut values: Vec<_> = series.iter().copied().collect();
        values.sort_by(f64::total_cmp);
        let n = values.len();
        let median = (values[n / 2] + values[(n - 1) / 2]) / 2.0;
        let p95 = values[(95 * n).div_ceil(100) - 1];
        Some((n,median,p95))
    }
}

#[test]
fn v0491_motion_load_keeps_three_conditions_and_percentiles_separate() {
    let mut samples = MotionLoadSamples::default();
    for (state,base) in [(AvatarMotionState::Idle,1.0),(AvatarMotionState::Listening,10.0),(AvatarMotionState::Talking,20.0)] {
        for n in 0..20 { samples.push(state,base+f64::from(n)); }
    }
    samples.push(AvatarMotionState::ExternalAnimation,999.0);
    assert_eq!(samples.summary(0),Some((20,10.5,19.0)));
    assert_eq!(samples.summary(1),Some((20,19.5,28.0)));
    assert_eq!(samples.summary(2),Some((20,29.5,38.0)));
}

pub(super) fn update_idle_breathing(
    time: Res<Time>,
    state: Res<ChatState>,
    mut avatar: ResMut<AvatarState>,
    settings: Res<AppSettings>,
    preview: Res<OperatorArmPreview>,
    mut motion_load: ResMut<MotionLoadSamples>,
    mut last_motion_log_seconds: Local<Option<f32>>,
    mut last_activity_state: Local<Option<AvatarMotionState>>,
    mut events: MessageWriter<AppEvent>,
    roots: Query<(Entity, &GlobalTransform, Option<&bevy_vrm1::prelude::RestWorldTransform>), With<VrmPath>>,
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
    let Some((root, root_transform, rest_root)) = roots
        .iter()
        .find(|(root, _, _)| avatar.entities.contains(root))
    else {
        return;
    };
    let timing_start = std::time::Instant::now();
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
    for right in [false, true] {
        let Some((upper_entity, upper_rest, lower_rest)) = arm_rest_chain(&rest_by_name, right)
        else { continue; };
        let Ok(parent) = parents.get(upper_entity) else {
            continue;
        };
        let Ok(parent_global) = global_transforms.get(parent.0) else {
            continue;
        };
        if let Some(target) = relaxed_upper_arm_rotation(
            upper_rest,
            lower_rest,
            root_transform.rotation(),
            parent_global.rotation(),
            arm_relaxation,
        ) {
            arm_targets.insert(upper_entity, target);
        }
    }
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
    let manual_pose = preview.active_at(time.elapsed()).is_some_and(|(target,_)| target == root);
    let (input_hip_offset,input_shoulder_angle) = operator_input_motion(input_motion_weight,input_motion_phase,manual_pose);
    let amplitude = if settings.idle_breathing_enabled {
        chest_breathing_offset(time.elapsed_secs_f64(), settings.idle_breathing_frequency_hz,
            settings.idle_breathing_strength, motion_scale)
    } else {
        0.0
    };
    let sigh_offset = avatar.sigh_started_at.map_or(0.0, |started| {
        let progress = (started.elapsed().as_secs_f32() / 2.5).clamp(0.0, 1.0);
        -0.02 * (std::f32::consts::PI * progress).sin().powi(2) * motion_scale
    });
    let combined_vertical_offset = (amplitude + sigh_offset).clamp(-0.02, 0.02);
    let heartbeat_offset = if settings.idle_heartbeat_enabled {
        heartbeat_displacement(time.elapsed_secs(),settings.idle_heartbeat_bpm,
            settings.idle_heartbeat_strength,motion_scale)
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
            rest_root.and_then(|rest| model_height_from_rest(rest.0, &rest_by_name)),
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
        motion_load.push(activity_state,timing_start.elapsed().as_secs_f64()*1000.0);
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


#[test]
fn v0475_three_identical_model_slots_have_separate_blink_phases() {
    let settings = AppSettings {idle_blink_interval_seconds:2.0,idle_blink_enabled:true,
        idle_blink_strength:1.0,..AppSettings::default()};
    let mut sampled = [0;3];
    for millis in (0..8000).step_by(5) {
        let t = f64::from(millis) / 1000.0;
        let phases = [0,2,3].map(|slot| idle_blink_for_slot(t,&settings,slot));
        assert!(phases.iter().filter(|w| **w > 0.5).count() <= 1);
        for (n, w) in sampled.iter_mut().zip(phases) { *n += usize::from(w > 0.5); }
    }
    assert!(sampled.iter().all(|count| *count > 30));
}

#[test]
fn v0477_breath_at_a_speaker_transition_uses_continuous_time() {
    let at = 1.4;
    let offset = |time| chest_breathing_offset(time,0.22,1.0,1.0);
    // Deadline comes between an idle frame and the first speaking frame.
    assert!((offset(at + 0.001) - offset(at - 0.001)).abs() < 0.00003);
    assert!(offset(at).abs() > 0.005);
    assert_eq!(chest_breathing_offset(f64::NAN,0.22,1.0,1.0),0.0);
}

#[test]
fn v0478_missing_left_upper_arm_does_not_suppress_right_relaxation() {
    let mut world = World::new();
    let mut bones = HashMap::new();
    for (name,x) in [("leftLowerArm",-0.8),("rightUpperArm",0.4),("rightLowerArm",0.8)] {
        bones.insert(name.to_owned(), (world.spawn_empty().id(),GlobalTransform::from_translation(Vec3::new(x,1.0,0.0))));
    }
    assert!(arm_rest_chain(&bones,false).is_none());
    let (_,upper,lower) = arm_rest_chain(&bones,true).unwrap();
    let pose = relaxed_upper_arm_rotation(upper,lower,Quat::IDENTITY,Quat::IDENTITY,0.5).unwrap();
    assert!((pose * Vec3::X).y < -0.4);
}

#[test]
fn v0479_weight_shift_scales_with_authored_model_height_and_stays_bounded() {
    let mut world = World::new();
    let height = |world: &mut World, metres| {
        let mut bones = HashMap::new();
        for (name,y) in [("head",metres),("leftFoot",0.0)] {
            bones.insert(name.into(),(world.spawn_empty().id(),GlobalTransform::from_translation(Vec3::Y * y)));
        }
        model_height_from_rest(GlobalTransform::IDENTITY,&bones)
    };
    let short = height(&mut world,1.0);
    let tall = height(&mut world,2.0);
    let offset = |t,h| idle_weight_shift_offset(t,1.0,0.5,1.0,h).0;
    let at = (0..2000).map(|i| f64::from(i) * 0.01)
        .find(|&t| offset(t,short).abs() > 0.0001).unwrap();
    assert!((offset(at,tall) / offset(at,short) - 2.0).abs() < 0.00001);
    assert!(offset(at,Some(1000.0)).abs() <= 0.014);
    assert_eq!(offset(at,Some(f32::NAN)),offset(at,None));
}


#[test]
fn v0480_arm_preview_restores_only_previously_owned_rotation_and_expires() {
    let mut world = World::new();
    let actor = world.spawn_empty().id();
    let other = world.spawn_empty().id();
    let mut preview = OperatorArmPreview::default();
    let start = std::time::Duration::from_secs(1);
    preview.request(actor,OperatorArmPose::Rest,start);
    assert_eq!(preview.active_at(start),Some((actor,OperatorArmPose::Rest)));
    assert_ne!(preview.active_at(start).map(|x| x.0),Some(other));
    let original = Quat::from_rotation_z(0.2);
    let applied = Quat::from_rotation_z(0.9);
    let mut arm = applied;
    assert!(preview.active_at(start + std::time::Duration::from_millis(1200)).is_none());
    restore_preview_rotation(&mut arm,original,applied);
    assert_eq!(arm,original);
    let mut newer_owner = Quat::from_rotation_x(0.5);
    restore_preview_rotation(&mut newer_owner,original,applied);
    assert_eq!(newer_owner,Quat::from_rotation_x(0.5));
}

#[test]
fn v0481_heartbeat_has_a_finite_displacement_limit() {
    for bpm in [f32::NAN,f32::INFINITY,-1000.0,40.0,72.0,160.0,10000.0] {
        for t in [f32::NAN,f32::INFINITY,-3.0,0.0,0.1,0.3,0.6,1.0,f32::MAX] {
            let z = heartbeat_displacement(t,bpm,3.0,3.0);
            assert!((0.0..=HEARTBEAT_MAX_METRES).contains(&z));
        }
    }
    assert_eq!(heartbeat_displacement(1.0,72.0,f32::NAN,1.0),0.0);
}

#[test]
fn v0482_manual_raised_arm_ignores_rapid_input_motion_while_active() {
    let mut world = World::new();
    let mut preview = OperatorArmPreview::default();
    let actor = world.spawn_empty().id();
    preview.request(actor,OperatorArmPose::Raise,std::time::Duration::ZERO);
    for millis in (0..1200).step_by(16) {
        let manual = preview.active_at(std::time::Duration::from_millis(millis)).is_some();
        assert_eq!(operator_input_motion(1.0,millis as f32 * 0.05,manual),(0.0,0.0));
    }
    preview.cancel();
    assert_ne!(operator_input_motion(1.0,0.2,false),(0.0,0.0));
}

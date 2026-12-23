//! Stage camera geometry only; does not depend on a webcam or avatar assets.

use bevy::{math::Vec3, prelude::Transform};

fn perspective_tangents(fov: f32, aspect: f32) -> (f32, f32) {
    let fov = if fov.is_finite() { fov.clamp(0.15, 2.1) } else { 0.6 };
    let aspect = if aspect.is_finite() { aspect.clamp(0.1, 8.0) } else { 16.0 / 9.0 };
    let vertical = (fov * 0.5).tan();
    (vertical * aspect, vertical)
}

/// Anchor around observed roots and estimated crowns; absent or invalid
/// geometry must not push the camera to a non-finite position.
pub(super) fn wide_from_actors(actors: &[(Vec3, Vec3)], aspect: f32, fov: f32) -> Option<Transform> {
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    let mut samples = Vec::new();
    for &(root, head) in actors {
        let height = head.y - root.y;
        if !root.is_finite() || !head.is_finite() || root.abs().max_element() > 100.0
            || head.abs().max_element() > 100.0 || !(0.15..=20.0).contains(&height) { continue; }
        let width = (height * 0.23).max(0.36);
        let crown = head + Vec3::Y * (height * 0.18);
        for point in [root - Vec3::X * width, root + Vec3::X * width,
            crown - Vec3::X * width, crown + Vec3::X * width] {
            low = low.min(point);
            high = high.max(point);
            samples.push(point);
        }
    }
    if samples.is_empty() { return None; }
    let aim = (low + high) * 0.5;
    let (tan_h, tan_v) = perspective_tangents(fov, aspect);
    let distance = samples.into_iter().map(|point| {
        let delta = point - aim;
        delta.z + (delta.x.abs() / (tan_h * 0.85)).max(delta.y.abs() / (tan_v * 0.85))
    }).fold(1.2_f32, f32::max) + 0.15;
    Some(Transform::from_translation(aim + Vec3::Z * distance).looking_at(aim, Vec3::Y))
}

pub(super) fn bound_auto_distance(camera: Transform, focus: Vec3, near: f32, far: f32) -> Transform {
    let forward = camera.rotation * Vec3::NEG_Z;
    let depth = (focus - camera.translation).dot(forward);
    if !depth.is_finite() || !near.is_finite() || !far.is_finite() || near <= 0.0 || far < near {
        return camera;
    }
    let bounded = depth.clamp(near, far);
    Transform::from_translation(camera.translation + forward * (depth - bounded))
        .with_rotation(camera.rotation).with_scale(camera.scale)
}

pub(super) fn group_focus(actors: &[(Vec3, Vec3)]) -> Option<Vec3> {
    actors.iter().filter(|(root, head)| root.is_finite() && head.is_finite()
        && root.abs().max_element() <= 100.0 && head.abs().max_element() <= 100.0)
        .map(|(root, head)| (root.min(*head), root.max(*head)))
        .reduce(|(lo, hi), (a, b)| (lo.min(a), hi.max(b)))
        .map(|(lo, hi)| (lo + hi) * 0.5)
}

pub(super) fn floor_segments(bounds: (f32, f32)) -> impl Iterator<Item = (Vec3, Vec3)> {
    let (left, right) = bounds;
    let span = (right - left).abs().clamp(2.0, 20.0);
    let start = (left + right) * 0.5 - span * 0.5;
    let end = start + span;
    let horizontal = (-2..=2).map(move |i| {
        let z = i as f32 * 0.5;
        (Vec3::new(start, 0.0, z), Vec3::new(end, 0.0, z))
    });
    let depth = (0..=8).map(move |i| {
        let x = start + span * i as f32 / 8.0;
        (Vec3::new(x, 0.0, -1.0), Vec3::new(x, 0.0, 1.0))
    });
    horizontal.chain(depth)
}

/// Top-down stage plan. Screen up points toward the back of the stage.
pub(super) fn overhead(actors: &[(Vec3, Vec3)], aspect: f32, fov: f32) -> Option<Transform> {
    let bounds = actors.iter().filter(|(root, head)| root.is_finite() && head.is_finite()
        && root.abs().max_element() <= 100.0 && head.abs().max_element() <= 100.0
        && (0.15..=20.0).contains(&(head.y - root.y)))
        .map(|(root, head)| (root.min(*head), root.max(*head)));
    let (low, high) = bounds.reduce(|(lo, hi), (a, b)| (lo.min(a), hi.max(b)))?;
    let center = ((low + high) * 0.5).with_y(high.y);
    let (tan_h, tan_v) = perspective_tangents(fov, aspect);
    let span = high - low;
    let height = ((span.x * 0.5 + 0.55) / (tan_h * 0.85))
        .max((span.z * 0.5 + 0.55) / (tan_v * 0.85)).max(1.2);
    Some(Transform::from_translation(center + Vec3::Y * height).looking_at(center, Vec3::NEG_Z))
}

/// One world-side normal for a two-person line, invariant under speaker swap.
fn pair_front(a: Vec3, b: Vec3) -> Option<Vec3> {
    let normal = (b - a).with_y(0.0).try_normalize()?.cross(Vec3::Y);
    let facing = if normal.z.abs() >= normal.x.abs() { normal.z } else { normal.x };
    Some(if facing < 0.0 { -normal } else { normal })
}

pub(super) fn paired_close(a: Vec3, b: Vec3, framing: CloseFraming, aspect: f32, fov: f32) -> Option<Transform> {
    let front = pair_front(a, b)?;
    Some(Transform::from_translation(framing.target + front * framing.distance(fov, aspect) + Vec3::Y * 0.08)
        .looking_at(framing.target, Vec3::Y))
}

pub(super) fn stage_shoulder_side(listener: Vec3, speaker: Vec3, requested: i8) -> i8 {
    let Some(front) = pair_front(listener, speaker) else { return requested; };
    let right = (speaker - listener).with_y(0.0).cross(Vec3::Y);
    if right.dot(front) < 0.0 { -requested } else { requested }
}

/// Reject impossible observations without losing the last good root-relative anchor.
#[derive(Clone, Copy, Default)]
pub(super) struct HeadSample(Option<Vec3>);

impl HeadSample {
    pub(super) fn anchor(&mut self, root: Vec3, observed: Option<Vec3>) -> Vec3 {
        if let Some(relative) = observed.map(|head| head - root)
            && relative.is_finite() && (0.15..=20.0).contains(&relative.y)
            && relative.length() <= 20.0
        {
            self.0 = Some(relative);
        }
        root + self.0.unwrap_or(Vec3::Y * 1.5)
    }
}

pub(super) const DEFAULT_CAMERA_DEGREES_PER_SEC: u16 = 120;

pub(super) fn camera_step(current: Transform, desired: Transform, cut: bool,
    delta_secs: f32, degrees_per_sec: u16) -> Transform {
    if cut { return desired; }
    let dt = delta_secs.clamp(0.0, 0.10);
    if !dt.is_finite() || dt <= 0.0 { return current; }
    let alpha = 1.0 - (-12.0 * dt).exp();
    let angle = current.rotation.angle_between(desired.rotation);
    let limit = f32::from(degrees_per_sec.clamp(30, 360)).to_radians() * dt;
    let rotation = if angle <= limit.min(0.001) {
        desired.rotation
    } else {
        current.rotation.slerp(desired.rotation, alpha.min(limit / angle))
    };
    let translation = if (current.translation - desired.translation).length_squared() <= 1.0e-6 {
        desired.translation
    } else {
        current.translation.lerp(desired.translation, alpha)
    };
    Transform { translation, rotation, ..current }
}

pub(super) fn camera_pose_changed(before: Transform, after: Transform) -> bool {
    before.translation.distance_squared(after.translation) > 1.0e-8
        || before.rotation.angle_between(after.rotation) > 1.0e-4
}

pub(super) struct ShotTransitions<S> {
    observed: Option<S>,
    pub(super) moved: u64,
}

impl<S> Default for ShotTransitions<S> {
    fn default() -> Self { Self { observed: None, moved: 0 } }
}

impl<S: Copy + PartialEq> ShotTransitions<S> {
    pub(super) fn observe(&mut self, shot: S, wants_move: bool, moved: bool) {
        if self.observed == Some(shot) { return; }
        if self.observed.is_some() && moved { self.moved = self.moved.saturating_add(1); }
        if self.observed.is_none() || moved || !wants_move { self.observed = Some(shot); }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewFrame { A, B, Restore }

pub(super) fn preview_frame(start: Duration, now: Duration, valid: bool) -> PreviewFrame {
    match (valid, now.saturating_sub(start).as_millis()) {
        (true, 0..=799) => PreviewFrame::A,
        (true, 800..=1599) => PreviewFrame::B,
        _ => PreviewFrame::Restore,
    }
}

#[derive(Default)]
pub(super) struct ManualHold(Option<Duration>);

impl ManualHold {
    pub(super) fn update(&mut self, requested: bool, follow: bool, now: Duration) -> bool {
        if !follow {
            self.0 = None;
        } else if requested {
            self.0 = Some(now.saturating_add(Duration::from_secs(5)));
        }
        if self.0.is_some_and(|until| now < until) { true } else { self.0 = None; false }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShoulderComposition {
    pub(super) transform: Transform,
    pub(super) foreground: Vec3,
}

pub(super) fn shoulder_over(
    listener_root: Vec3, listener_head: Vec3, face: Vec3, side: i8, aspect: f32, fov: f32,
) -> Option<ShoulderComposition> {
    let height = listener_head.y - listener_root.y;
    if !listener_root.is_finite() || !listener_head.is_finite() || !face.is_finite()
        || ![listener_root, listener_head, face].iter().all(|v| v.abs().max_element() <= 100.0)
        || !(0.15..=20.0).contains(&height) || side == 0 { return None; }
    let toward_face = (face - listener_root).with_y(0.0).try_normalize()?;
    let right = toward_face.cross(Vec3::Y);
    let offset = right * height.clamp(0.8, 2.5) * 0.18 * f32::from(side.signum());
    let foreground = listener_head - Vec3::Y * (0.24 * height) + offset;
    let initial_eye = foreground - toward_face * 1.0 + offset * 0.35 + Vec3::Y * 0.18;
    let aim = face.lerp(foreground, 0.25);
    let forward = (aim - initial_eye).try_normalize()?;
    let view_right = forward.cross(Vec3::Y).try_normalize()?;
    let up = view_right.cross(forward);
    let (tan_h, tan_v) = perspective_tangents(fov, aspect);
    let retreat = [face, foreground].into_iter().map(|point| {
        let delta = point - initial_eye;
        let need = (delta.dot(view_right).abs() / (0.7 * tan_h)).max(delta.dot(up).abs() / (0.7 * tan_v));
        need - delta.dot(forward)
    }).fold(0.0_f32, f32::max) + 0.08;
    let eye = initial_eye - forward * retreat;
    if (foreground - eye).dot(forward) >= (face - eye).dot(forward) { return None; }
    Some(ShoulderComposition {
        transform: Transform::from_translation(eye).looking_at(aim, Vec3::Y), foreground,
    })
}

#[derive(Clone, Copy)]
pub(super) struct CloseFraming {
    pub(super) target: Vec3,
    root_at_capture: Vec3,
    half_extent: f32,
}

impl CloseFraming {
    pub(super) fn from_bones(root: Vec3, head: Vec3) -> Option<Self> {
        let height = head.y - root.y;
        if !root.is_finite() || !head.is_finite() || !(0.15..=20.0).contains(&height) {
            return None;
        }
        Some(Self {
            // Keep head and mouth biased toward the center, not the top edge.
            target: head - Vec3::Y * (height * 0.08),
            root_at_capture: root,
            half_extent: (height * 0.27).max(0.42),
        })
    }

    pub(super) fn from_face(root: Vec3, head: Vec3, eyes: [Option<Vec3>; 2]) -> Option<Self> {
        let mut frame = Self::from_bones(root, head)?;
        let height = head.y - root.y;
        let radius = (height * 0.25).clamp(0.15, 0.65);
        let mut samples = eyes.into_iter().flatten()
            .filter(|eye| eye.is_finite() && eye.distance(head) <= radius && eye.y > root.y);
        if let Some(first) = samples.next() {
            frame.target = samples.next().map_or(first, |second| first.lerp(second, 0.5));
            // Move the optical center without reducing the previous safe vertical extent.
            frame.half_extent += ((frame.target.y - head.y).abs() * 0.5).min(radius * 0.5);
        }
        Some(frame)
    }

    /// Retain the shot's relative head anchor, but track deliberate cast moves.
    /// Compute from the original snapshot; per-frame head animation does not
    /// move the shot and successive layout changes cannot accumulate drift.
    pub(super) fn following_root(mut self, root: Vec3) -> Option<Self> {
        let target = self.target + (root - self.root_at_capture);
        if !target.is_finite() {
            return None;
        }
        self.target = target;
        self.root_at_capture = root;
        Some(self)
    }

    pub(super) fn bust_height(mut self, value: i8) -> Self {
        let shift = f32::from(value.clamp(-100, 100)) * self.half_extent * 0.0015;
        self.target.y += shift;
        self.half_extent += shift.abs();
        self
    }

    pub(super) fn offset(self, fov: f32, aspect: f32, side: i8) -> Vec3 {
        let distance = self.distance(fov, aspect);
        let yaw = 27_f32.to_radians() * f32::from(side.signum());
        Vec3::new(distance * yaw.sin(), 0.08, distance * yaw.cos())
    }

    pub(super) fn distance(self, fov: f32, aspect: f32) -> f32 {
        let (horizontal, vertical) = perspective_tangents(fov, aspect);
        // Compute for the tighter canvas dimension, with extra depth margin.
        (self.half_extent / vertical.min(horizontal) + self.half_extent * 0.25).max(1.05)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tall_head_keeps_its_vertical_and_depth_anchors() {
        let root = Vec3::new(2.0, 0.5, 0.3);
        let head = Vec3::new(2.1, 3.4, 0.6);
        let close = CloseFraming::from_bones(root, head).unwrap();
        assert_eq!(close.target.x, head.x);
        assert_eq!(close.target.z, head.z);
        assert!((close.target.y - 3.168).abs() < 0.001);
        let short = CloseFraming::from_bones(root, root + Vec3::Y).unwrap();
        assert!(close.distance(0.6, 1.7) > short.distance(0.6, 1.7));
    }

    #[test]
    fn diagonal_shots_mirror_their_direction_without_changing_distance() {
        let frame = CloseFraming::from_bones(Vec3::ZERO, Vec3::Y * 1.5).unwrap();
        let directly = frame.offset(0.6, 1.7, 0);
        let left = frame.offset(0.6, 1.7, -1);
        let right = frame.offset(0.6, 1.7, 1);
        assert!(left.x < 0.0 && right.x > 0.0 && directly.x == 0.0);
        assert!((left.x + right.x).abs() < 1e-6 && (left.z - right.z).abs() < 1e-6);
        assert!((left.length() - directly.length()).abs() < 1e-6);
    }

    #[test]
    fn portrait_uses_the_narrower_horizontal_dimension() {
        let frame = CloseFraming::from_bones(Vec3::ZERO, Vec3::Y * 1.7).unwrap();
        for aspect in [0.5625_f32, 1.0, 1.777] {
            let tangent = (0.6_f32 * 0.5).tan() * aspect.min(1.0_f32);
            assert!(frame.distance(0.6, aspect) * tangent > frame.half_extent);
        }
        assert!(frame.distance(0.6, 0.5625) > frame.distance(0.6, 1.777));
    }

    #[test]
    fn frozen_close_shot_tracks_cast_layout_without_drift() {
        let initial_root = Vec3::new(1.38, 0.0, 0.0);
        let frame = CloseFraming::from_bones(initial_root, initial_root + Vec3::Y * 1.5).unwrap();
        for slot_x in [-2.76, 0.0, 2.6, 1.38] {
            let root = Vec3::new(slot_x, 0.0, 0.0);
            let moved = frame.following_root(root).unwrap();
            assert!((moved.target.x - slot_x).abs() <= 1e-6);
            assert_eq!(moved.target.y, frame.target.y);
        }
        assert_eq!(frame.following_root(initial_root).unwrap().target, frame.target);
        assert!(frame.following_root(Vec3::splat(f32::NAN)).is_none());
    }

    #[test]
    fn invalid_or_unpropagated_head_has_no_close_framing() {
        assert!(CloseFraming::from_bones(Vec3::ZERO, Vec3::ZERO).is_none());
        assert!(CloseFraming::from_bones(Vec3::ZERO, Vec3::new(f32::NAN, 1.0, 0.0)).is_none());
        assert!(CloseFraming::from_bones(Vec3::Y, Vec3::ZERO).is_none());
    }
}

use std::time::Duration;

const SPEAKER_DWELL: Duration = Duration::from_millis(240);
const SHOT_HOLD: Duration = Duration::from_millis(650);

/// Keeps a briefly heard listener response from pulling the shot away.
/// A mute or explicit stop always resets immediately.
pub(super) struct SpeakerLatch<S> {
    shown: Option<(S, Duration)>,
    candidate: Option<(S, Duration)>,
    last_audible: Option<Duration>,
}

impl<S> Default for SpeakerLatch<S> {
    fn default() -> Self {
        Self { shown: None, candidate: None, last_audible: None }
    }
}

impl<S: Copy + Eq> SpeakerLatch<S> {
    pub(super) fn update(
        &mut self,
        audible: Option<S>,
        silent_hold: Duration,
        reset: bool,
        instant: bool,
        now: Duration,
    ) -> Option<S> {
        if reset || (audible.is_none() && self.last_audible.is_none_or(|last| now.saturating_sub(last) >= silent_hold)) {
            *self = Self::default();
            return None;
        }
        let Some(next) = audible else {
            self.candidate = None;
            return self.shown.map(|(speaker, _)| speaker);
        };
        self.last_audible = Some(now);
        if instant || self.shown.is_none() {
            self.shown = Some((next, now));
            self.candidate = None;
        } else if let Some((current, since)) = self.shown {
            if current == next {
                self.candidate = None;
            } else {
                let candidate_since = match self.candidate {
                    Some((speaker, pending_since)) if speaker == next => pending_since,
                    _ => {
                        self.candidate = Some((next, now));
                        now
                    }
                };
                if now.saturating_sub(candidate_since) >= SPEAKER_DWELL
                    && now.saturating_sub(since) >= SHOT_HOLD
                {
                    self.shown = Some((next, now));
                    self.candidate = None;
                }
            }
        }
        self.shown.map(|(speaker, _)| speaker)
    }
}

#[cfg(test)]
mod latch_tests {
    use super::*;

    #[test]
    fn smooth_shot_ignores_short_interjections_and_returns_wide() {
        let mut latch = SpeakerLatch::default();
        let ms = Duration::from_millis;
        assert_eq!(latch.update(Some(1), Duration::from_secs(3), false, false, ms(0)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(400)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(620)), Some(1));
        assert_eq!(latch.update(None, Duration::from_secs(3), false, false, ms(700)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(750)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(1000)), Some(2));
        assert_eq!(latch.update(None, Duration::ZERO, false, false, ms(1020)), None);
    }

    #[test]
    fn recent_shot_does_not_switch_early_even_if_candidate_is_stable() {
        let mut latch = SpeakerLatch::default();
        let ms = Duration::from_millis;
        assert_eq!(latch.update(Some(1), Duration::from_secs(3), false, false, ms(0)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(10)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(300)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, false, ms(650)), Some(2));
    }

    #[test]
    fn instant_and_reset_never_wait_for_shot_hold() {
        let mut latch = SpeakerLatch::default();
        let ms = Duration::from_millis;
        assert_eq!(latch.update(Some(1), Duration::from_secs(3), false, false, ms(0)), Some(1));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), false, true, ms(1)), Some(2));
        assert_eq!(latch.update(Some(2), Duration::from_secs(3), true, true, ms(2)), None);
        assert_eq!(latch.update(None, Duration::from_secs(3), false, false, ms(3)), None);
    }
}

pub(super) fn listener_target<T: Copy + Eq>(
    listener: T,
    fallback: T,
    speaker: Option<(T, T)>,
) -> T {
    speaker
        .filter(|(actor, _)| listener != *actor)
        .map_or(fallback, |(_, head)| head)
}

#[cfg(test)]
mod gaze_tests {
    use super::listener_target;

    #[test]
    fn only_listeners_target_the_current_speaker_and_can_return_to_camera() {
        let fallback = 99;
        assert_eq!(listener_target(1, fallback, Some((1, 11))), fallback);
        assert_eq!(listener_target(2, fallback, Some((1, 11))), 11);
        assert_eq!(listener_target(1, fallback, Some((2, 22))), 22);
        assert_eq!(listener_target(2, fallback, Some((2, 22))), fallback);
        assert_eq!(listener_target(1, fallback, None), fallback);
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CastArrangement {
    #[default]
    Row,
    CenterHost,
    Arc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct StageMargins {
    pub(super) left: u8,
    pub(super) right: u8,
}
impl Default for StageMargins {
    fn default() -> Self { Self {left:5,right:5} }
}
impl StageMargins {
    fn normalized(self) -> Self { Self {left:self.left.min(25),right:self.right.min(25)} }
    pub(super) fn sides(self) -> (f32,f32) {
        let bounded = self.normalized();
        (f32::from(bounded.left) / 100.0, f32::from(bounded.right) / 100.0)
    }
}

pub(super) fn inset_wide_camera(camera: Transform, focus: Vec3, aspect: f32, fov: f32, margins: StageMargins) -> Transform {
    let (left,right) = margins.sides();
    let forward = camera.rotation * Vec3::NEG_Z;
    let depth = (focus - camera.translation).dot(forward);
    if !depth.is_finite() || depth < 0.1 { return camera; }
    // 5% per edge is already included in the ordinary wide shot's padding.
    let scale = (0.90 / (1.0 - left - right)).max(1.0);
    let new_depth = depth * scale;
    let (tan_h,_) = perspective_tangents(fov, aspect);
    let offset = (left - right) * tan_h * new_depth;
    Transform {translation:camera.translation - forward * (new_depth - depth)
        - (camera.rotation * Vec3::X) * offset, ..camera}
}

#[test]
fn v0496_arc_and_line_keep_four_actors_distinct_and_in_order_after_normalization() {
    let mut layout = CastLayout {arrangement:CastArrangement::Arc,arc_degrees:255,..Default::default()};
    layout.normalize();
    assert_eq!(layout.arc_degrees,140);
    let arc: Vec<_> = std::iter::once(Vec3::ZERO).chain((0..3).map(|i| layout.guest_position(i,3))).collect();
    assert!(arc.windows(2).all(|p| p[0].x < p[1].x));
    assert!(arc[1].z > 0.1 && arc[2].z > 0.1 && arc[3].z.abs() < 1e-5);
    let positions: Vec<_> = arc.iter().map(|&root| (root,root + Vec3::Y * 1.6)).collect();
    assert!(wide_from_actors(&positions,1.0,0.6).unwrap().translation.is_finite());
    let mut line = layout;
    line.arrangement = CastArrangement::Row;
    assert!((0..3).all(|i| line.guest_position(i,3).z == 0.0));
}

#[test]
fn v0497_asymmetric_stage_margins_shift_focus_toward_the_available_side() {
    let camera = Transform::from_xyz(0.0,0.0,6.0);
    let left = inset_wide_camera(camera,Vec3::ZERO,1.0,0.6,StageMargins {left:25,right:5});
    let right = inset_wide_camera(camera,Vec3::ZERO,1.0,0.6,StageMargins {left:5,right:25});
    assert!(left.translation.x < 0.0 && right.translation.x > 0.0);
    assert!(left.translation.z > camera.translation.z);
    assert_eq!(inset_wide_camera(camera,Vec3::ZERO,1.0,0.6,StageMargins::default()),camera);
    assert_eq!(StageMargins {left:255,right:255}.sides(),(0.25,0.25));
}

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct CastLayout {
    pub(super) spacing: f32,
    pub(super) mirrored: bool,
    pub(super) arrangement: CastArrangement,
    pub(super) arc_degrees: u16,
    pub(super) margins: StageMargins,
}

impl Default for CastLayout {
    fn default() -> Self {
        Self { spacing: 1.38, mirrored: false, arrangement: CastArrangement::Row, arc_degrees:80, margins:StageMargins::default() }
    }
}

impl CastLayout {
    pub(super) const MIN_SPACING: f32 = 0.80;
    pub(super) const MAX_SPACING: f32 = 2.60;

    pub(super) fn normalize(&mut self) {
        self.arc_degrees = self.arc_degrees.clamp(20,140);
        self.margins = self.margins.normalized();
        self.spacing = if self.spacing.is_finite() {
            self.spacing.clamp(Self::MIN_SPACING, Self::MAX_SPACING)
        } else {
            Self::default().spacing
        };
    }

    pub(super) fn signed_width(self, extras: usize) -> f32 {
        let slope = if self.mirrored { -self.spacing } else { self.spacing };
        slope * extras as f32
    }

    pub(super) fn guest_x(self, zero_based: usize) -> f32 {
        let ordinal = zero_based.saturating_add(1);
        match self.arrangement {
            CastArrangement::Row | CastArrangement::Arc => self.signed_width(ordinal),
            CastArrangement::CenterHost => {
                let left = ordinal % 2 == 1;
                let distance = self.signed_width(ordinal.div_ceil(2));
                if left { -distance } else { distance }
            }
        }
    }

    pub(super) fn guest_position(self, zero_based: usize, extras: usize) -> Vec3 {
        if self.arrangement != CastArrangement::Arc { return Vec3::X * self.guest_x(zero_based); }
        let slots = extras.max(zero_based.saturating_add(1)).max(1);
        let half = 0.5 * f32::from(self.arc_degrees.clamp(20,140)).to_radians();
        let theta = -half + (2.0 * half) * ((zero_based + 1) as f32 / slots as f32);
        let radius = self.spacing.clamp(Self::MIN_SPACING,Self::MAX_SPACING) * slots as f32 / (2.0 * half);
        let x = radius * (theta.sin() + half.sin());
        let z = radius * (theta.cos() - half.cos());
        Vec3::new(if self.mirrored {-x} else {x},0.0,z)
    }

    pub(super) fn bounds(self, extras: usize) -> (f32, f32) {
        match self.arrangement {
            CastArrangement::Row | CastArrangement::Arc => {
                let end = if self.arrangement == CastArrangement::Arc && extras != 0 {
                    self.guest_position(extras - 1, extras).x
                } else { self.signed_width(extras) };
                (end.min(0.0), end.max(0.0))
            }
            CastArrangement::CenterHost => {
                let a = -self.signed_width(extras.div_ceil(2));
                let b = self.signed_width(extras / 2);
                (a.min(b), a.max(b))
            }
        }
    }
}

pub(super) fn reorder_member<T>(members: &mut [T], index: usize, step: isize) -> bool {
    let Some(next) = index.checked_add_signed(step) else { return false };
    if index >= members.len() || next >= members.len() || index == next {
        return false;
    }
    members.swap(index, next);
    true
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn reordered_cast_keeps_slot_ids_and_mirrors_without_changing_width() {
        let mut slots = [2, 5, 8];
        assert!(reorder_member(&mut slots, 1, -1));
        assert!(!reorder_member(&mut slots, 0, -1));
        assert_eq!(slots, [5, 2, 8]);
        let normal = CastLayout::default();
        let mirrored = CastLayout { mirrored: true, ..normal };
        assert_eq!(normal.signed_width(3), -mirrored.signed_width(3));
    }

    #[test]
    fn centered_host_alternates_guests_and_bounds_every_actor() {
        let layout = CastLayout { arrangement: CastArrangement::CenterHost, ..CastLayout::default() };
        assert_eq!((0..4).map(|ix| layout.guest_x(ix)).collect::<Vec<_>>(),
                   vec![-1.38, 1.38, -2.76, 2.76]);
        assert_eq!(layout.bounds(3), (-2.76, 1.38));
        let mirrored = CastLayout { mirrored: true, ..layout };
        assert_eq!(mirrored.bounds(3), (-1.38, 2.76));
        for count in 0..=20 {
            for arrangement in [layout, mirrored, CastLayout::default()] {
                let (left, right) = arrangement.bounds(count);
                assert!(left <= 0.0 && right >= 0.0);
                for x in (0..count).map(|ix| arrangement.guest_x(ix)) {
                    assert!((left..=right).contains(&x));
                }
            }
        }
    }

    #[test]
    fn old_presets_default_and_invalid_spacing_is_bounded() {
        let mut layout: CastLayout = serde_json::from_str(r#"{"mirrored":true}"#).unwrap();
        assert_eq!(layout.signed_width(1), -1.38);
        layout.spacing = 500.0;
        layout.normalize();
        assert_eq!(layout.spacing, CastLayout::MAX_SPACING);
        layout.spacing = f32::NAN;
        layout.normalize();
        assert_eq!(layout.spacing, CastLayout::default().spacing);
    }
}

// Keep staged body yaw additive and separate from mouth/bone poses.
use bevy::math::Quat;

#[derive(Default)]
pub(super) struct BodyTurn {
    previous: Option<(Quat, Quat, f32)>,
}

impl BodyTurn {
    const MAX_YAW: f32 = 14.0_f32.to_radians();

    pub(super) fn desired_yaw(&self, speaker: Option<Vec3>, listener: Vec3, current: Quat) -> f32 {
        let Some(delta) = speaker.map(|target| (target - listener).with_y(0.0)) else { return 0.0; };
        if !delta.is_finite() || delta.length_squared() < 1.0e-6 { return 0.0; }
        let owned = self.previous.filter(|(_, last, _)| current.dot(*last).abs() >= 0.999_999);
        let base = owned.map_or(current, |(base, _, _)| base);
        let forward = (base * Vec3::Z).with_y(0.0).try_normalize().unwrap_or(Vec3::Z);
        let right = Vec3::Y.cross(forward);
        let (side, depth) = (delta.dot(right), delta.dot(forward));
        if depth < 0.0 && side.abs() <= delta.length() * 0.01 {
            // On the rear seam pick a deterministic side (or keep the last
            // applied side) rather than oscillating with tracking noise.
            return owned.filter(|(_, _, yaw)| yaw.abs() > 1.0e-4)
                .map_or(Self::MAX_YAW, |(_, _, yaw)| yaw.signum() * Self::MAX_YAW);
        }
        side.atan2(depth).clamp(-Self::MAX_YAW, Self::MAX_YAW)
    }

    pub(super) fn update(
        &mut self,
        current: Quat,
        desired: f32,
        delta: f32,
        yield_control: bool,
    ) -> Option<Quat> {
        let owns = self.previous.take()
            .filter(|(_, last, _)| current.dot(*last).abs() >= 0.999_999);
        if yield_control {
            // Restore our contribution only if the root still has our last rotation.
            return owns.map(|(base, _, _)| base);
        }
        let (base, _, previous) = owns.unwrap_or((current, current, 0.0));
        let blend = 1.0 - (-9.0 * delta.clamp(0.0, 0.1)).exp();
        let yaw = previous + (desired - previous) * blend;
        if yaw.abs() < 1e-4 && desired.abs() < 1e-4 {
            return owns.map(|(base, _, _)| base);
        }
        let rotation = (Quat::from_rotation_y(yaw) * base).normalize();
        self.previous = Some((base, rotation, yaw));
        Some(rotation)
    }
}

#[cfg(test)]
mod body_tests {
    use super::*;

    #[test]
    fn repeated_calls_never_accumulate_yaw_and_handoff_restores_the_base() {
        let base = Quat::from_rotation_x(0.1);
        let mut control = BodyTurn::default();
        let desired = control.desired_yaw(Some(Vec3::X * 1000.0), Vec3::ZERO, base);
        let mut current = base;
        for _ in 0..200 {
            current = control.update(current, desired, 0.01, false).unwrap();
            assert!(current.angle_between(base) < 15_f32.to_radians());
        }
        assert!(current.angle_between(base) > 0.2);
        assert_eq!(control.update(current, desired, 0.01, true), Some(base));
        assert!(control.update(base, desired, 0.01, true).is_none());
    }

    #[test]
    fn handoff_does_not_undo_an_external_rotation() {
        let mut driver = BodyTurn::default();
        let base = Quat::IDENTITY;
        let desired = driver.desired_yaw(Some(Vec3::NEG_X), Vec3::ZERO, base);
        assert!(desired < 0.0);
        driver.update(base, desired, 0.2, false).unwrap();
        assert!(driver.update(Quat::from_rotation_y(1.0), desired, 0.01, true).is_none());
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CastPerformance {
    WaitingForSample,
    Stable,
    ConsiderReducingLoad,
}

pub(super) fn cast_performance(visible_actors: usize, fps: Option<f64>) -> CastPerformance {
    match fps.filter(|fps| fps.is_finite() && *fps > 0.0) {
        None => CastPerformance::WaitingForSample,
        Some(fps) if visible_actors >= 3 && fps < 30.0 => CastPerformance::ConsiderReducingLoad,
        Some(_) => CastPerformance::Stable,
    }
}

#[cfg(test)]
mod performance_tests {
    use super::*;

    #[test]
    fn advisory_does_not_invent_fps_or_offer_unnecessary_reductions() {
        use CastPerformance::*;
        assert_eq!(cast_performance(3, None), WaitingForSample);
        assert_eq!(cast_performance(3, Some(f64::NAN)), WaitingForSample);
        assert_eq!(cast_performance(2, Some(22.0)), Stable);
        assert_eq!(cast_performance(3, Some(22.0)), ConsiderReducingLoad);
        assert_eq!(cast_performance(5, Some(42.0)), Stable);
    }
}

/// Screen-space framing guide. Keep model proportions bounded and never ask a
/// caller to draw a box for a degenerate or non-finite projection.
pub(super) fn speaker_outline(
    head: bevy::math::Vec2,
    feet: bevy::math::Vec2,
) -> Option<(bevy::math::Vec2, bevy::math::Vec2)> {
    use bevy::math::Vec2;
    let height = feet.y - head.y;
    if !head.is_finite() || !feet.is_finite() || !(10.0..=3000.0).contains(&height) {
        return None;
    }
    let padding = (height * 0.16).clamp(7.0, 90.0);
    Some((
        Vec2::new(head.x.min(feet.x) - padding, head.y - padding * 0.75),
        Vec2::new(head.x.max(feet.x) + padding, feet.y + padding * 0.25),
    ))
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use bevy::math::Vec2;

    #[test]
    fn outline_limits_padding_and_rejects_invalid_model_projections() {
        let (a, b) = speaker_outline(Vec2::new(50.0, 60.0), Vec2::new(55.0, 220.0)).unwrap();
        assert!(a.x < 50.0 && b.x > 55.0 && a.y < 60.0 && b.y > 220.0);
        assert!(speaker_outline(Vec2::ZERO, Vec2::ZERO).is_none());
        assert!(speaker_outline(Vec2::ZERO, Vec2::splat(f32::NAN)).is_none());
    }
}

pub(super) fn vrma_owns_face(vrma_active: bool, prefer_vrma: bool) -> bool {
    vrma_active && prefer_vrma
}

#[cfg(test)]
mod expression_priority_tests {
    use super::vrma_owns_face;

    #[test]
    fn animation_has_priority_only_while_both_enabled_and_active() {
        assert!(!vrma_owns_face(false, false));
        assert!(!vrma_owns_face(false, true));
        assert!(!vrma_owns_face(true, false));
        assert!(vrma_owns_face(true, true));
    }
}

#[cfg(test)]
fn projected(camera: Transform, point: Vec3, aspect: f32, fov: f32) -> Option<(f32, f32, f32)> {
    let relative = camera.rotation.inverse() * (point - camera.translation);
    let depth = -relative.z;
    if depth <= 0.0 || !depth.is_finite() { return None; }
    let vertical = (fov * 0.5).tan();
    Some((relative.x / (depth * vertical * aspect), relative.y / (depth * vertical), depth))
}

#[test]
fn v0360_portrait_wide_fits_three_unequal_crowns_even_with_depth_offsets() {
    let sample = [
        (Vec3::new(-2.2, 0.0, 0.28), Vec3::new(-2.2, 2.7, 0.28)),
        (Vec3::ZERO, Vec3::new(0.0, 1.7, 0.0)),
        (Vec3::new(2.0, 0.0, 1.0), Vec3::new(2.0, 1.15, 1.0)),
    ];
    let aspect = 9.0 / 16.0;
    let fov = 0.62;
    let camera = wide_from_actors(&sample, aspect, fov).unwrap();
    for (root, head) in sample {
        for point in [root, head, head + Vec3::Y * 0.18 * (head.y - root.y)] {
            let (x, y, _) = projected(camera, point, aspect, fov).unwrap();
            assert!(x.abs() < 0.9 && y.abs() < 0.9, "{point:?} -> {x}, {y}");
        }
    }
    assert!(wide_from_actors(&[(Vec3::ZERO, Vec3::splat(f32::NAN))], aspect, fov).is_none());
}

#[test]
fn v0361_ultrawide_close_preserves_vertical_margin_for_face_and_crown() {
    let root = Vec3::new(1.5, 0.5, 0.2);
    let head = root + Vec3::Y * 2.8;
    let framing = CloseFraming::from_bones(root, head).unwrap();
    let aspect = 32.0 / 9.0;
    let fov = 0.54;
    for side in [-1, 0, 1] {
        let camera = Transform::from_translation(framing.target + framing.offset(fov, aspect, side))
            .looking_at(framing.target, Vec3::Y);
        for point in [head, head + Vec3::Y * 2.8 * 0.18] {
            let (x, y, _) = projected(camera, point, aspect, fov).unwrap();
            assert!(x.abs() < 0.92 && y.abs() < 0.92, "{point:?} -> {x}, {y}");
        }
    }
}

#[test]
fn v0362_both_shoulder_compositions_keep_speakers_face_and_nearer_foreground_in_view() {
    let listener = Vec3::new(0.0, 0.0, 1.0);
    let listener_head = listener + Vec3::Y * 1.7;
    let face = Vec3::new(0.45, 1.55, -0.8);
    let right_axis = (face - listener).with_y(0.0).normalize().cross(Vec3::Y);
    for side in [-1, 1] {
        let shot = shoulder_over(listener, listener_head, face, side, 9.0 / 16.0, 0.58).unwrap();
        let (x, y, depth) = projected(shot.transform, face, 9.0 / 16.0, 0.58).unwrap();
        let (fx, fy, fd) = projected(shot.transform, shot.foreground, 9.0 / 16.0, 0.58).unwrap();
        assert!((shot.foreground - listener_head).dot(right_axis) * f32::from(side) > 0.0);
        assert!(fd < depth && x.abs().max(y.abs()).max(fx.abs()).max(fy.abs()) < 0.8);
    }
    assert!(shoulder_over(listener, listener_head, listener_head, 1, 1.0, 0.58).is_none());
}

#[test]
fn v0363_three_200ms_interjections_do_not_cut_but_sustained_speaker_does() {
    let ms = Duration::from_millis;
    let hold = Duration::from_secs(3);
    let mut latch = SpeakerLatch::default();
    assert_eq!(latch.update(Some(0), hold, false, false, ms(0)), Some(0));
    for (start, speaker) in [(800, 2), (1300, 3), (1800, 2)] {
        for time in [start, start + 100, start + 200] {
            assert_eq!(latch.update(Some(speaker), hold, false, false, ms(time)), Some(0));
        }
        assert_eq!(latch.update(Some(0), hold, false, false, ms(start + 201)), Some(0));
    }
    assert_eq!(latch.update(Some(3), hold, false, false, ms(2300)), Some(0));
    assert_eq!(latch.update(Some(3), hold, false, false, ms(3300)), Some(3));
}

#[test]
fn v0364_long_silence_expires_at_three_seconds_but_mute_and_stop_reset_immediately() {
    let ms = Duration::from_millis;
    let hold = Duration::from_secs(3);
    let mut latch = SpeakerLatch::default();
    assert_eq!(latch.update(Some(2), hold, false, false, ms(10)), Some(2));
    assert_eq!(latch.update(None, hold, false, false, ms(3009)), Some(2));
    assert_eq!(latch.update(None, hold, false, false, ms(3010)), None);
    assert_eq!(latch.update(Some(2), hold, false, false, ms(4000)), Some(2));
    assert_eq!(latch.update(None, hold, true, false, ms(4001)), None);
    assert_eq!(latch.update(None, hold, false, false, ms(4002)), None);
}

#[cfg(test)]
#[test]
fn v0365_manual_hold_blocks_three_cuts_then_returns_to_current_speaker() {
    let mut hold = ManualHold::default();
    let mut latch = SpeakerLatch::default();
    for (ms, audible, expected) in [(0, 1, true), (800, 2, true), (2400, 3, true),
        (4999, 4, true), (5000, 4, false)] {
        let now = Duration::from_millis(ms);
        let current = latch.update(Some(audible), Duration::from_secs(3), false, true, now);
        let manual = hold.update(ms == 0, true, now);
        assert_eq!(manual, expected);
        assert_eq!(if manual { None } else { current }, if expected { None } else { Some(4) });
    }
    assert!(hold.update(true, true, Duration::from_secs(6)));
    assert!(!hold.update(false, false, Duration::from_secs(7)));
    assert!(!hold.update(false, true, Duration::from_secs(7)));
}

#[cfg(test)]
#[test]
fn v0366_overhead_separates_coincident_frontal_positions() {
    let a = Vec3::new(0.0, 1.0, -1.0);
    let b = Vec3::new(0.0, 1.0, 1.0);
    let frontal = Transform::from_xyz(0.0, 1.0, 8.0);
    let fov = 0.6;
    let aspect = 16.0 / 9.0;
    let p = |camera, point| projected(camera, point, aspect, fov).unwrap();
    assert_eq!(p(frontal, a).0, p(frontal, b).0);
    assert_eq!(p(frontal, a).1, p(frontal, b).1);
    let top = overhead(&[(a - Vec3::Y * 1.5, a), (b - Vec3::Y * 1.5, b)], aspect, fov).unwrap();
    let (a, b) = (p(top, a), p(top, b));
    assert!(a.1 > 0.25 && b.1 < -0.25 && a.1 < 0.85 && b.1 > -0.85);
    assert!(overhead(&[(Vec3::ZERO, Vec3::splat(f32::NAN))], aspect, fov).is_none());
}

#[cfg(test)]
#[test]
fn v0367_bust_height_extremes_move_body_in_expected_direction() {
    let head = Vec3::Y * 1.65;
    let bust = head * 0.84;
    let base = CloseFraming::from_bones(Vec3::ZERO, head).unwrap();
    let (fov, aspect) = (0.6, 1.77);
    let y = |height| {
        let frame = base.bust_height(height);
        let view = super::cast_close_camera(frame, fov, aspect, super::cast_stage::CameraShot::Selected);
        assert!(projected(view, head, aspect, fov).unwrap().1.abs() < 0.85);
        projected(view, bust, aspect, fov).unwrap().1
    };
    assert!(y(-100) > y(100) + 0.2);
    assert_eq!(y(-128), y(-100));
    assert_eq!(y(127), y(100));
}

#[cfg(test)]
#[test]
fn v0368_dolly_tracks_plus_minus_two_metres_with_invariant_face_margin() {
    let face = Vec3::new(0.03, 1.55, 0.0);
    let base = CloseFraming::from_bones(Vec3::ZERO, face).unwrap();
    let (fov, aspect) = (0.6, 9.0 / 16.0);
    let mut reference: Option<(f32, f32)> = None;
    for x in [0.0, -2.0, 2.0, -2.0, 0.0] {
        let root = Vec3::X * x;
        let moved = base.following_root(root).unwrap();
        let camera = super::cast_close_camera(moved, fov, aspect, super::cast_stage::CameraShot::SelectedLeft);
        let (dx, dy, _) = projected(camera, face + root, aspect, fov).unwrap();
        let (rx, ry) = *reference.get_or_insert((dx, dy));
        assert!(dx.abs() < 0.20 && dy.abs() < 0.25);
        assert!((dx - rx).abs() < 1e-5 && (dy - ry).abs() < 1e-5);
    }
}

#[cfg(test)]
#[test]
fn v0369_alternating_pair_retains_opposite_gaze_and_world_side() {
    let a = Vec3::new(-0.8, 0.0, -0.7);
    let b = Vec3::new(0.8, 0.0, 0.7);
    let fov = 0.6;
    let aspect = 1.77;
    let front = pair_front(a, b).unwrap();
    assert_eq!(Some(front), pair_front(b, a));
    let mut seen = Vec::new();
    for (speaker, listener) in [(a, b), (b, a), (a, b)] {
        let face = speaker + Vec3::Y * 1.6;
        let frame = CloseFraming::from_bones(speaker, face).unwrap();
        let view = paired_close(speaker, listener, frame, aspect, fov).unwrap();
        let facing_point = face + (listener - speaker).normalize() * 0.1;
        let x = |point| projected(view, point, aspect, fov).unwrap().0;
        seen.push((x(facing_point) - x(face)).signum());
        assert!((view.translation - a).dot(front) > 0.0);
        for side in [-1, 1] {
            let shoulder = shoulder_over(listener, listener + Vec3::Y * 1.6, frame.target,
                stage_shoulder_side(listener, frame.target, side), aspect, fov).unwrap();
            assert!((shoulder.transform.translation - a).dot(front) * f32::from(side) > 0.0);
        }
    }
    assert_eq!(seen, [1.0, -1.0, 1.0]);
}

#[cfg(test)]
#[test]
fn v0370_tall_crown_does_not_pull_frame_away_from_real_eyes() {
    let root = Vec3::ZERO;
    let head = Vec3::new(0.0, 2.05, 0.10);
    let eyes = [Vec3::new(-0.052, 1.68, 0.20), Vec3::new(0.052, 1.68, 0.20)];
    let (fov, aspect) = (0.6, 16.0 / 9.0);
    let aim = |eyes| CloseFraming::from_face(root, head, eyes).unwrap();
    let frame = aim(eyes.map(Some));
    let fallback = aim([None, Some(Vec3::splat(f32::NAN))]);
    let camera = |framing: CloseFraming| super::cast_close_camera(framing, fov, aspect,
        super::cast_stage::CameraShot::Selected);
    let mid = eyes[0].lerp(eyes[1], 0.5);
    let center = projected(camera(frame), mid, aspect, fov).unwrap();
    assert!(center.0.abs() < 0.001 && center.1.abs() < 0.001);
    assert!(projected(camera(fallback), mid, aspect, fov).unwrap().1.abs() > 0.14);
    assert!(projected(camera(frame), head + Vec3::Y * 0.12, aspect, fov).unwrap().1 < 0.95);
}

#[cfg(test)]
#[test]
fn v0371_single_50m_head_sample_preserves_good_anchor_and_wide_shot() {
    let mut samples = HeadSample::default();
    let root = Vec3::new(1.0, 0.0, 1.0);
    let head = root + Vec3::Y * 1.8;
    let good = samples.anchor(root, Some(head));
    let wide = |head| wide_from_actors(&[(root, head)], 1.77, 0.6).unwrap();
    assert_eq!(wide(good), wide(samples.anchor(root, Some(root + Vec3::Y * 50.0))));
    assert_eq!(good, samples.anchor(root, Some(head)));
    let shifted = root + Vec3::X * 2.0;
    assert_eq!(head + Vec3::X * 2.0, samples.anchor(shifted, Some(shifted + Vec3::Y * 50.0)));
}

#[cfg(test)]
#[test]
fn v0374_reduced_motion_never_emits_an_intermediate_pose() {
    let a = Transform::from_xyz(0.0, 1.0, 4.0).looking_at(Vec3::Y, Vec3::Y);
    let b = Transform::from_xyz(2.0, 2.0, 4.0).looking_at(Vec3::Y, Vec3::Y);
    assert_ne!(a, b);
    for dt in [0.0, 0.001, 0.016, 0.5] {
        assert_eq!(camera_step(a, b, true, dt, 120), b);
        assert_eq!(camera_step(b, a, true, dt, 120), a);
    }
    assert_ne!(camera_step(a, b, false, 0.016, 120), b);
}

#[cfg(test)]
#[test]
fn v0375_long_frame_gap_respects_configured_angular_step_and_cuts_bypass_it() {
    let a = Transform::IDENTITY;
    let b = Transform::from_rotation(Quat::from_rotation_y(170.0_f32.to_radians()));
    for rate in [30, 120, 360] {
        let advanced = camera_step(a, b, false, 0.5, rate);
        let measured = advanced.rotation.angle_between(a.rotation).to_degrees();
        assert!((measured - f32::from(rate) * 0.1).abs() < 0.05, "{rate}: {measured}");
        assert_eq!(camera_step(a, b, true, 0.5, rate), b);
    }
    assert_eq!(camera_step(a, b, false, 0.0, 120), a);
}

#[cfg(test)]
#[test]
fn v0376_directly_behind_turn_is_bounded_and_removed_speaker_restores_original() {
    let base = Quat::from_rotation_y(0.7);
    let mut driver = BodyTurn::default();
    let mut current = base;
    let rear = -(base * Vec3::Z) * 3.0;
    for i in 0..200 {
        let noise = Vec3::X * if i % 2 == 0 { 0.001 } else { -0.001 };
        let aim = driver.desired_yaw(Some(rear + noise), Vec3::ZERO, current);
        assert_eq!(aim, BodyTurn::MAX_YAW);
        current = driver.update(current, aim, 0.02, false).unwrap();
        assert!(current.angle_between(base) <= BodyTurn::MAX_YAW + 1.0e-4);
    }
    assert!(current.angle_between(base) > 0.24);
    for _ in 0..200 {
        let aim = driver.desired_yaw(None, Vec3::ZERO, current);
        if let Some(next) = driver.update(current, aim, 0.02, false) { current = next; }
    }
    assert_eq!(current, base);
}

#[cfg(test)]
#[test]
fn v0378_twenty_requests_count_distinct_moving_transitions_only_and_restart_zeroes() {
    let mut counter = ShotTransitions::default();
    counter.observe(0, false, false);
    for n in 1..=20 {
        let moving = n % 2 == 1;
        let shot = n;
        counter.observe(shot, moving, false); // first frame may not advance
        counter.observe(shot, moving, moving);
        for _ in 0..3 { counter.observe(shot, moving, moving); }
    }
    assert_eq!(counter.moved, 10);
    assert_eq!(ShotTransitions::<u8>::default().moved, 0);
}

#[cfg(test)]
#[test]
fn v0380_one_and_eight_actor_auto_shots_obey_distance_bounds() {
    let aspect = 0.5625;
    let fov = 0.6;
    let (near, far) = (5.0, 8.0);
    for count in [1, 8] {
        let actors = (0..count).map(|i| {
            let root = Vec3::X * (i as f32 * 1.5);
            (root, root + Vec3::Y * 1.6)
        }).collect::<Vec<_>>();
        let focus = group_focus(&actors).unwrap();
        let raw = wide_from_actors(&actors, aspect, fov).unwrap();
        let depth = |camera: Transform| (focus - camera.translation).dot(camera.rotation * Vec3::NEG_Z);
        let bounded = bound_auto_distance(raw, focus, near, far);
        assert!((depth(bounded) - if count == 1 { near } else { far }).abs() < 1.0e-4);
        assert_eq!(bounded.rotation, raw.rotation);
        assert_eq!(bound_auto_distance(raw, focus, f32::NAN, far), raw);
    }
}

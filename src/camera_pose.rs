//! Bounded 2D arm-pose data and geometry derived from camera landmarks.
//!
//! This module deliberately exposes planar cues only. It does not infer depth
//! or claim full-body motion capture.

use bevy::prelude::{EulerRot, Quat};
use serde::Deserialize;

pub(crate) const CAMERA_ARM_MAX_DELTA_RADIANS: f32 = 0.55;
const CAMERA_ARM_MIN_CONFIDENCE: f64 = 0.6;
const CAMERA_ARM_MIN_SEGMENT_LENGTH: f32 = 0.06;

#[derive(Clone, Copy, Deserialize)]
pub(crate) struct CameraLandmark {
    x: f64,
    y: f64,
    confidence: f64,
}

#[derive(Clone, Copy, Deserialize)]
pub(crate) struct CameraArmLandmarks {
    shoulder: CameraLandmark,
    elbow: CameraLandmark,
    wrist: CameraLandmark,
}

#[derive(Clone, Copy, Deserialize)]
pub(crate) struct CameraArmPose {
    left: Option<CameraArmLandmarks>,
    right: Option<CameraArmLandmarks>,
}

impl CameraArmPose {
    pub(crate) fn bounded(self) -> Option<Self> {
        let valid_point = |point: CameraLandmark| {
            point.x.is_finite()
                && point.y.is_finite()
                && (0.0..=1.0).contains(&point.x)
                && (0.0..=1.0).contains(&point.y)
                && point.confidence.is_finite()
                && (CAMERA_ARM_MIN_CONFIDENCE..=1.0).contains(&point.confidence)
        };
        let valid_arm = |arm: CameraArmLandmarks| {
            valid_point(arm.shoulder)
                && valid_point(arm.elbow)
                && valid_point(arm.wrist)
                && planar_angle(arm.shoulder, arm.elbow).is_some()
                && planar_angle(arm.elbow, arm.wrist).is_some()
        };
        let bounded = Self {
            left: self.left.filter(|arm| valid_arm(*arm)),
            right: self.right.filter(|arm| valid_arm(*arm)),
        };
        (bounded.left.is_some() || bounded.right.is_some()).then_some(bounded)
    }

    pub(crate) fn angles(self) -> [Option<f32>; 4] {
        let arm_angles = |arm: Option<CameraArmLandmarks>| {
            arm.map(|arm| {
                [
                    planar_angle(arm.shoulder, arm.elbow),
                    planar_angle(arm.elbow, arm.wrist),
                ]
            })
            .unwrap_or([None, None])
        };
        let left = arm_angles(self.left);
        let right = arm_angles(self.right);
        [left[0], left[1], right[0], right[1]]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArmCalibrationIssue {
    BothMissing,
    LeftMissing,
    RightMissing,
    ShouldersTooClose,
}

impl ArmCalibrationIssue {
    pub(crate) fn hint(self, japanese: bool) -> &'static str {
        match (self, japanese) {
            (Self::BothMissing, true) => "両腕の肩・ひじ・手首をカメラに映してください",
            (Self::LeftMissing, true) => "左腕の肩・ひじ・手首をカメラに映してください",
            (Self::RightMissing, true) => "右腕の肩・ひじ・手首をカメラに映してください",
            (Self::ShouldersTooClose, true) => "正面を向いて、両肩が離れて映るようにしてください",
            (Self::BothMissing, false) => "Show both shoulders, elbows and wrists",
            (Self::LeftMissing, false) => "Show the left shoulder, elbow and wrist",
            (Self::RightMissing, false) => "Show the right shoulder, elbow and wrist",
            (Self::ShouldersTooClose, false) => "Face forward so the shoulders appear separately",
        }
    }
}

pub(crate) fn arm_calibration(pose: Option<CameraArmPose>) -> Result<[f32; 4], ArmCalibrationIssue> {
    use ArmCalibrationIssue::*;
    let pose = pose.and_then(CameraArmPose::bounded).ok_or(BothMissing)?;
    let (left, right) = match (pose.left, pose.right) {
        (Some(left), Some(right)) => (left, right),
        (Some(_), None) => return Err(RightMissing),
        (None, Some(_)) => return Err(LeftMissing),
        (None, None) => return Err(BothMissing),
    };
    // Horizontal separation avoids calibrating side-on or collapsed shoulders.
    if (left.shoulder.x - right.shoulder.x).abs() < 0.08 {
        return Err(ShouldersTooClose);
    }
    match pose.angles() {
        [Some(a), Some(b), Some(c), Some(d)] => Ok([a, b, c, d]),
        _ => Err(BothMissing),
    }
}

pub(crate) fn store_arm_calibration(
    baseline: &mut Option<[f32; 4]>, pose: Option<CameraArmPose>,
) -> Result<(), ArmCalibrationIssue> {
    *baseline = Some(arm_calibration(pose)?);
    Ok(())
}

pub(crate) fn camera_head_offset(
    yaw_pitch_roll: [f32; 3], gains: [f32; 3], strength: f32,
) -> Quat {
    let axis = |i: usize| (yaw_pitch_roll[i] * gains[i].clamp(0.0, 2.0)
        * strength.clamp(0.0, 1.0)).clamp(-1.2, 1.2);
    Quat::from_euler(EulerRot::YXZ, axis(0), axis(1), axis(2))
}

fn planar_angle(start: CameraLandmark, end: CameraLandmark) -> Option<f32> {
    let dx = (end.x - start.x) as f32;
    let dy = (end.y - start.y) as f32;
    let length = dx.hypot(dy);
    (length.is_finite() && length >= CAMERA_ARM_MIN_SEGMENT_LENGTH).then(|| dy.atan2(dx))
}

pub(crate) fn wrapped_angle_delta(angle: f32, baseline: f32) -> f32 {
    (angle - baseline + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI
}


/// Reflect calibrated deltas, not raw landmarks or stored physical-arm baselines.
pub(crate) fn routed_arm_deltas(
    angles: [Option<f32>; 4], baseline: [f32; 4], mirror: bool, strength: f32,
) -> [Option<f32>; 4] {
    let mut deltas = std::array::from_fn(|i| angles[i].map(|angle| {
        wrapped_angle_delta(angle, baseline[i])
            .clamp(-CAMERA_ARM_MAX_DELTA_RADIANS, CAMERA_ARM_MAX_DELTA_RADIANS)
            * strength.clamp(0.0, 1.0)
    }));
    if mirror {
        deltas = [deltas[2], deltas[3], deltas[0], deltas[1]].map(|delta| delta.map(|x| -x));
    }
    deltas
}

pub(crate) fn pose_blends(follow_hz: f32, return_seconds: f32, dt: f32) -> (f32, f32) {
    let factor = |rate: f32| 1.0 - f32::exp(-rate * dt.max(0.0));
    (factor(follow_hz.clamp(1.0, 60.0)), factor(3.0 / return_seconds.clamp(0.05, 3.0)))
}

#[test]
fn v0445_mirror_routes_left_cue_to_right_and_preserves_missing_side() {
    let angles = [Some(0.3), Some(0.5), None, None];
    let baseline = [0.1, 0.2, 0.6, 0.9];
    let plain = routed_arm_deltas(angles, baseline, false, 1.0);
    let mirrored = routed_arm_deltas(angles, baseline, true, 1.0);
    assert!((plain[0].unwrap() - 0.2).abs() < 1e-5);
    assert!((plain[1].unwrap() - 0.3).abs() < 1e-5);
    assert_eq!(plain[2..], [None, None]);
    assert_eq!(mirrored, [None, None, plain[0].map(|x| -x), plain[1].map(|x| -x)]);
}
#[test]
fn v0449_response_and_return_have_independent_95_percent_times() {
    let (follow, slow_return) = pose_blends(3.0 / 0.1, 0.8, 0.1);
    assert!((follow - 0.9502).abs() < 0.001 && slow_return < 0.32);
    assert!((pose_blends(30.0, 0.8, 0.8).1 - 0.9502).abs() < 0.001);
    assert_eq!(pose_blends(30.0, 0.2, 0.1).0, follow);
    assert_eq!(pose_blends(15.0, 0.8, 0.1).1, slow_return);
}


#[test]
fn v0450_max_pitch_with_zero_yaw_and_roll_stays_on_pitch_axis() {
    let output = camera_head_offset([0.0, 1.2, 0.0], [2.0, 1.0, 2.0], 1.0);
    assert!(output.angle_between(Quat::from_rotation_x(1.2)) <= 1e-5);
    let (yaw, pitch, roll) = output.to_euler(EulerRot::YXZ);
    assert!(yaw.abs() < 1e-5 && roll.abs() < 1e-5 && (pitch - 1.2).abs() < 1e-5);
    let limited = camera_head_offset([0.8, 0.0, 0.0], [0.25, 2.0, 2.0], 1.0);
    assert!((limited.to_euler(EulerRot::YXZ).0 - 0.2).abs() < 1e-5);
}

#[cfg(test)]
fn v045x_arm(shoulder_x: f64, wrist_y: f64) -> CameraArmLandmarks {
    let point = |x, y| CameraLandmark { x, y, confidence: 0.9 };
    CameraArmLandmarks {
        shoulder: point(shoulder_x, 0.6),
        elbow: point(shoulder_x + 0.07, 0.48),
        wrist: point(shoulder_x + 0.16, wrist_y),
    }
}

#[test]
fn v0451_coincident_shoulders_never_replace_last_calibration() {
    let arm = v045x_arm(0.3, 0.36);
    let mut baseline = Some([0.5; 4]);
    assert_eq!(store_arm_calibration(&mut baseline, Some(CameraArmPose {left:Some(arm), right:Some(arm)})),
        Err(ArmCalibrationIssue::ShouldersTooClose));
    assert_eq!(baseline, Some([0.5; 4]));
    assert!(store_arm_calibration(&mut baseline, Some(CameraArmPose {
        left:Some(arm), right:Some(v045x_arm(0.6, 0.36)),
    })).is_ok());
    assert_ne!(baseline, Some([0.5; 4]));
}

#[test]
fn v0452_missing_right_wrist_reports_only_right_side() {
    let mut right = v045x_arm(0.6, 0.38);
    right.wrist.confidence = 0.0; // in the Swift wire format this omits only the right arm
    let issue = arm_calibration(Some(CameraArmPose {
        left: Some(v045x_arm(0.3, 0.35)), right: Some(right),
    })).unwrap_err();
    let hint = issue.hint(true);
    assert_eq!(issue, ArmCalibrationIssue::RightMissing);
    assert!(hint.contains("右腕") && hint.contains("手首") && !hint.contains("左腕"));
}

#[test]
fn v0453_occlusion_for_three_seconds_does_not_hold_the_other_arm() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let calibration = arm_calibration(Some(CameraArmPose {
        left: Some(v045x_arm(0.3, 0.32)), right: Some(v045x_arm(0.6, 0.32)),
    })).unwrap();
    let mut previous = None;
    for millis in (0..=3000).step_by(100) {
        let at = start + Duration::from_millis(millis);
        let fraction = at.duration_since(start).as_secs_f64() / 3.0;
        let left = v045x_arm(0.3, 0.32 + fraction * 0.075);
        let pose = CameraArmPose { left: Some(left), right: None }.bounded().unwrap();
        let delta = routed_arm_deltas(pose.angles(), calibration, false, 1.0);
        let next = delta[1].unwrap();
        if let Some(previous) = previous { assert!(next > previous); }
        assert_eq!(delta[2..], [None, None]);
        previous = Some(next);
    }
    assert!(previous.unwrap() > 0.16);
}


#[test]
fn v0468_signed_pose_correction_wraps_both_directions_across_179_degrees() {
    let from = 179.0_f32.to_radians();
    let to = -179.0_f32.to_radians();
    let ahead = wrapped_angle_delta(to, from).to_degrees();
    let back = wrapped_angle_delta(from, to).to_degrees();
    assert!((ahead - 2.0).abs() < 0.001, "{ahead}");
    assert!((back + 2.0).abs() < 0.001, "{back}");
    let plain = routed_arm_deltas([Some(to), None, None, None], [from, 0.0, 0.0, 0.0], false, 1.0);
    let mirror = routed_arm_deltas([Some(to), None, None, None], [from, 0.0, 0.0, 0.0], true, 1.0);
    assert!((plain[0].unwrap().to_degrees() - 2.0).abs() < 0.001);
    assert!((mirror[2].unwrap().to_degrees() + 2.0).abs() < 0.001);
}

//! Bounded 2D arm-pose data and geometry derived from camera landmarks.
//!
//! This module deliberately exposes planar cues only. It does not infer depth
//! or claim full-body motion capture.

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

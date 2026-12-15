//! Bounded parser and frame state for the VMC OSC face, eye, and Humanoid channels.
//!
//! The receiver accepts an allowlist of VRM-compatible face names, bounded
//! head-relative eye targets, and standard VMC Humanoid bone poses. Bone poses
//! are parsed and buffered here; rig mapping and application happen in the
//! Bevy runtime.

use std::collections::HashMap;

use bevy::prelude::*;
use bevy_vrm1::prelude::{ChildSearcher, Initialized, RestTransform, VrmBone};

use super::{AppSettings, AvatarState};

const MAX_PACKET_BYTES: usize = 8 * 1024;
const MAX_BUNDLE_DEPTH: usize = 4;
const MAX_MESSAGES: usize = 128;
const MAX_BLEND_NAME_BYTES: usize = 64;
const FACE_FRAME_FRESHNESS_SECONDS: f64 = 0.5;
const MAX_EYE_TARGET_COORDINATE_METRES: f32 = 2.0;
const MAX_BONE_POSITION_METRES: f32 = 5.0;
const MAX_ROOT_POSITION_METRES: f32 = 100.0;
const MIN_BONE_ROTATION_LENGTH_SQUARED: f32 = 1.0e-8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FaceChannel {
    Happy,
    Angry,
    Sad,
    Relaxed,
    Surprised,
    Blink,
    A,
    I,
    U,
    E,
    O,
}

impl FaceChannel {
    pub const COUNT: usize = 11;

    pub const fn index(self) -> usize {
        match self {
            Self::Happy => 0,
            Self::Angry => 1,
            Self::Sad => 2,
            Self::Relaxed => 3,
            Self::Surprised => 4,
            Self::Blink => 5,
            Self::A => 6,
            Self::I => 7,
            Self::U => 8,
            Self::E => 9,
            Self::O => 10,
        }
    }

    fn from_vmc_name(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "joy" | "happy" => Self::Happy,
            "angry" => Self::Angry,
            "sorrow" | "sad" => Self::Sad,
            "fun" | "relaxed" => Self::Relaxed,
            "surprised" | "surprise" => Self::Surprised,
            "blink" | "blink_l" | "blink_r" => Self::Blink,
            "a" => Self::A,
            "i" => Self::I,
            "u" => Self::U,
            "e" => Self::E,
            "o" => Self::O,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FaceEvent {
    Blend(FaceChannel, f32),
    Apply,
    EyeTarget {
        enabled: bool,
        position: [f32; 3],
    },
    RootPose {
        position: Vec3,
        rotation: Quat,
    },
    BonePose {
        name: &'static str,
        position: Vec3,
        rotation: Quat,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BonePose {
    pub name: &'static str,
    pub position: Vec3,
    pub rotation: Quat,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RootPose {
    pub position: Vec3,
    pub rotation: Quat,
}

#[derive(Clone, Copy)]
struct InputChannels {
    face: bool,
    bones: bool,
    root: bool,
}

impl InputChannels {
    fn accepts(self, event: &FaceEvent) -> bool {
        match event {
            FaceEvent::Blend(..) | FaceEvent::Apply | FaceEvent::EyeTarget { .. } => self.face,
            FaceEvent::BonePose { .. } => self.bones,
            FaceEvent::RootPose { .. } => self.root,
        }
    }
}

#[derive(Default)]
pub struct FaceFrameState {
    pending_weights: [f32; FaceChannel::COUNT],
    weights: [f32; FaceChannel::COUNT],
    pending_face_since: Option<f64>,
    last_frame_seconds: Option<f64>,
    eye_target: Option<[f32; 3]>,
    last_eye_update_seconds: Option<f64>,
    pending_root_pose: Option<RootPose>,
    root_pose: Option<RootPose>,
    last_root_update_seconds: Option<f64>,
    pending_bones: Vec<BonePose>,
    bones: Vec<BonePose>,
    pending_bones_dirty: bool,
    bone_last_seen_seconds: HashMap<&'static str, f64>,
    last_source: Option<std::net::SocketAddr>,
    received_frames: u64,
}

impl FaceFrameState {
    /// Ingest all events from one completely parsed OSC datagram.
    ///
    /// Blend values remain buffered until `/VMC/Ext/Blend/Apply`; bone poses
    /// are committed together at the end of each datagram because VMC does not
    /// require a Blend/Apply message to terminate Humanoid pose updates.
    pub fn ingest(
        &mut self,
        events: &[FaceEvent],
        source: std::net::SocketAddr,
        now_seconds: f64,
    ) -> bool {
        self.ingest_datagram(events, source, now_seconds, InputChannels {
            face: true,
            bones: true,
            root: true,
        })
    }

    // Also called on quiet frames so toggling a channel off discards its data
    // even if no new datagram arrives before it is re-enabled.
    fn maintain_channels(&mut self, channels: InputChannels, now_seconds: f64) {
        if !channels.face || self.pending_face_since.is_some_and(|first| {
            !now_seconds.is_finite() || now_seconds < first || now_seconds - first > FACE_FRAME_FRESHNESS_SECONDS
        }) {
            self.pending_weights.fill(0.0);
            self.pending_face_since = None;
        }
        if !channels.face {
            self.weights.fill(0.0);
            self.last_frame_seconds = None;
            self.eye_target = None;
            self.last_eye_update_seconds = None;
        }
        if !channels.bones {
            self.pending_bones.clear();
            self.bones.clear();
            self.pending_bones_dirty = false;
            self.bone_last_seen_seconds.clear();
        }
        if !channels.root {
            self.clear_root_pose();
        }
    }

    fn ingest_datagram(
        &mut self,
        events: &[FaceEvent],
        source: std::net::SocketAddr,
        now_seconds: f64,
        channels: InputChannels,
    ) -> bool {
        self.maintain_channels(channels, now_seconds);
        if !now_seconds.is_finite() {
            return false;
        }
        let mut committed = false;
        for event in events.iter().filter(|event| channels.accepts(event)) {
            if self.last_source != Some(source) {
                // Apply alone carries no pose and cannot finish another sender's frame.
                if matches!(event, FaceEvent::Apply) {
                    continue;
                }
                self.clear();
                self.last_source = Some(source);
            }
            match *event {
                FaceEvent::Blend(channel, weight) => {
                    self.pending_weights[channel.index()] = weight.clamp(0.0, 1.0);
                    self.pending_face_since.get_or_insert(now_seconds);
                }
                FaceEvent::Apply => {
                    if self.pending_face_since.take().is_some() {
                        self.weights = self.pending_weights;
                        self.pending_weights = [0.0; FaceChannel::COUNT];
                        self.last_frame_seconds = Some(now_seconds);
                        self.received_frames = self.received_frames.saturating_add(1);
                        committed = true;
                    }
                }
                FaceEvent::EyeTarget { enabled, position } => {
                    self.eye_target = enabled.then_some(position);
                    self.last_eye_update_seconds = Some(now_seconds);
                }
                FaceEvent::RootPose { position, rotation } => {
                    self.pending_root_pose = Some(RootPose { position, rotation });
                }
                FaceEvent::BonePose {
                    name,
                    position,
                    rotation,
                } => {
                    self.pending_bones.retain(|pose| pose.name != name);
                    self.pending_bones.push(BonePose {
                        name,
                        position,
                        rotation,
                    });
                    self.pending_bones_dirty = true;
                }
            }
        }
        if self.pending_bones_dirty {
            // Keep poses from other datagrams so senders may split a Humanoid
            // pose set across packets; within this datagram, the last pose for
            // a bone wins.
            for pose in std::mem::take(&mut self.pending_bones) {
                self.bones.retain(|current| current.name != pose.name);
                self.bones.push(pose);
                self.bone_last_seen_seconds.insert(pose.name, now_seconds);
            }
            self.pending_bones_dirty = false;
        }
        if let Some(root_pose) = self.pending_root_pose.take() {
            self.root_pose = Some(root_pose);
            self.last_root_update_seconds = Some(now_seconds);
        }
        committed
    }

    pub fn clear(&mut self) {
        self.maintain_channels(InputChannels { face: false, bones: false, root: false }, 0.0);
        self.last_source = None;
    }

    pub fn clear_root_pose(&mut self) {
        self.pending_root_pose = None;
        self.root_pose = None;
        self.last_root_update_seconds = None;
    }

    pub fn is_fresh(&self, now_seconds: f64) -> bool {
        now_seconds.is_finite()
            && self.last_frame_seconds.is_some_and(|received| {
                now_seconds >= received && now_seconds - received <= FACE_FRAME_FRESHNESS_SECONDS
            })
    }

    /// Return a fresh VMC v2.8+ head-relative eye target, if enabled.
    pub fn eye_target(&self, now_seconds: f64) -> Option<[f32; 3]> {
        let received = self.last_eye_update_seconds?;
        (now_seconds.is_finite()
            && now_seconds >= received
            && now_seconds - received <= FACE_FRAME_FRESHNESS_SECONDS)
            .then_some(self.eye_target?)
    }

    pub fn bone_poses(&self, now_seconds: f64) -> Option<impl Iterator<Item = &BonePose> + '_> {
        let has_fresh_bone = self.bones.iter().any(|pose| {
            self.bone_last_seen_seconds
                .get(pose.name)
                .is_some_and(|received| {
                    now_seconds.is_finite()
                        && now_seconds >= *received
                        && now_seconds - *received <= FACE_FRAME_FRESHNESS_SECONDS
                })
        });
        has_fresh_bone.then(|| {
            self.bones.iter().filter(move |pose| {
                self.bone_last_seen_seconds
                    .get(pose.name)
                    .is_some_and(|received| {
                        now_seconds.is_finite()
                            && now_seconds >= *received
                            && now_seconds - *received <= FACE_FRAME_FRESHNESS_SECONDS
                    })
            })
        })
    }

    pub fn root_pose(&self, now_seconds: f64) -> Option<RootPose> {
        let received = self.last_root_update_seconds?;
        (now_seconds.is_finite()
            && now_seconds >= received
            && now_seconds - received <= FACE_FRAME_FRESHNESS_SECONDS)
            .then_some(self.root_pose?)
    }

    pub fn weight(&self, channel: FaceChannel) -> f32 {
        self.weights[channel.index()].clamp(0.0, 1.0)
    }

    pub fn values(&self) -> [f32; FaceChannel::COUNT] {
        self.weights
    }

    pub fn last_source(&self) -> Option<std::net::SocketAddr> {
        self.last_source
    }

    pub fn received_frames(&self) -> u64 {
        self.received_frames
    }
}

pub fn calibrated_weight(raw: f32, neutral_baseline: f32) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let baseline = if neutral_baseline.is_finite() {
        neutral_baseline.clamp(0.0, 0.95)
    } else {
        0.0
    };
    ((raw.clamp(0.0, 1.0) - baseline) / (1.0 - baseline)).clamp(0.0, 1.0)
}

/// Convert a VMC v2.8+ head-relative eye target through the saved head rest pose.
pub fn eye_target_world(rest_transform: &GlobalTransform, position: [f32; 3]) -> Vec3 {
    rest_transform
        .to_matrix()
        .transform_point3(Vec3::from_array(position))
}

/// Parse one OSC message or bundle. Invalid datagrams are rejected atomically.
pub fn parse_datagram(packet: &[u8]) -> Result<Vec<FaceEvent>, &'static str> {
    if packet.is_empty() || packet.len() > MAX_PACKET_BYTES {
        return Err("packet_size");
    }
    let mut events = Vec::new();
    let mut message_count = 0;
    parse_packet(packet, 0, &mut message_count, &mut events)?;
    Ok(events)
}

fn parse_packet(
    packet: &[u8],
    depth: usize,
    message_count: &mut usize,
    events: &mut Vec<FaceEvent>,
) -> Result<(), &'static str> {
    if packet.starts_with(b"#bundle\0") {
        if depth >= MAX_BUNDLE_DEPTH || packet.len() < 16 {
            return Err("bundle_depth_or_header");
        }
        let mut cursor = 16;
        while cursor < packet.len() {
            let size_end = cursor.checked_add(4).ok_or("bundle_length_overflow")?;
            let size_bytes: [u8; 4] = packet
                .get(cursor..size_end)
                .ok_or("truncated_bundle_element_size")?
                .try_into()
                .map_err(|_| "truncated_bundle_element_size")?;
            let size = u32::from_be_bytes(size_bytes) as usize;
            cursor = size_end;
            if size == 0 || size % 4 != 0 {
                return Err("invalid_bundle_element_size");
            }
            let end = cursor.checked_add(size).ok_or("bundle_length_overflow")?;
            let element = packet.get(cursor..end).ok_or("truncated_bundle_element")?;
            parse_packet(element, depth + 1, message_count, events)?;
            cursor = end;
        }
        return Ok(());
    }

    *message_count = (*message_count)
        .checked_add(1)
        .ok_or("message_count_overflow")?;
    if *message_count > MAX_MESSAGES {
        return Err("too_many_messages");
    }
    parse_message(packet, events)
}

fn parse_message(packet: &[u8], events: &mut Vec<FaceEvent>) -> Result<(), &'static str> {
    let mut cursor = 0;
    let address = read_osc_string(packet, &mut cursor)?;
    let tags = read_osc_string(packet, &mut cursor)?;
    if address == "/VMC/Ext/Blend/Apply" {
        if tags != "," || cursor != packet.len() {
            return Err("invalid_blend_apply");
        }
        events.push(FaceEvent::Apply);
        return Ok(());
    }
    if address == "/VMC/Ext/Set/Eye" {
        if tags != ",ifff" {
            return Err("invalid_eye_target_types");
        }
        let enabled = read_osc_i32(packet, &mut cursor)?;
        if enabled != 0 && enabled != 1 {
            return Err("invalid_eye_target_enabled");
        }
        let mut position = [0.0; 3];
        for coordinate in &mut position {
            *coordinate = read_osc_f32(packet, &mut cursor)?;
            if !coordinate.is_finite() {
                return Err("non_finite_eye_target");
            }
            *coordinate = coordinate.clamp(
                -MAX_EYE_TARGET_COORDINATE_METRES,
                MAX_EYE_TARGET_COORDINATE_METRES,
            );
        }
        if cursor != packet.len() {
            return Err("trailing_eye_target_data");
        }
        events.push(FaceEvent::EyeTarget {
            enabled: enabled == 1,
            position,
        });
        return Ok(());
    }
    if address == "/VMC/Ext/Root/Pos" {
        let includes_mr_transform = match tags {
            ",sfffffff" => false,
            ",sfffffffffffff" => true,
            _ => return Err("invalid_root_pose_types"),
        };
        let name = read_osc_string(packet, &mut cursor)?;
        if name.len() > MAX_BLEND_NAME_BYTES {
            return Err("root_name_too_long");
        }
        let mut position = Vec3::ZERO;
        for axis in [&mut position.x, &mut position.y, &mut position.z] {
            *axis = read_osc_f32(packet, &mut cursor)?;
            if !axis.is_finite() || axis.abs() > MAX_ROOT_POSITION_METRES {
                return Err("invalid_root_position");
            }
        }
        let x = read_osc_f32(packet, &mut cursor)?;
        let y = read_osc_f32(packet, &mut cursor)?;
        let z = read_osc_f32(packet, &mut cursor)?;
        let w = read_osc_f32(packet, &mut cursor)?;
        let rotation = Quat::from_xyzw(x, y, z, w);
        let rotation_length_squared = rotation.length_squared();
        if !rotation.is_finite()
            || !rotation_length_squared.is_finite()
            || !(MIN_BONE_ROTATION_LENGTH_SQUARED..=16.0).contains(&rotation_length_squared)
        {
            return Err("invalid_root_rotation");
        }
        if includes_mr_transform {
            // VMC 2.1 adds MR scale and offset. Validate the extension so a
            // malformed known message cannot partially mutate this datagram;
            // this receiver currently applies only the model position/rotation.
            for _ in 0..6 {
                let value = read_osc_f32(packet, &mut cursor)?;
                if !value.is_finite() || value.abs() > MAX_ROOT_POSITION_METRES {
                    return Err("invalid_root_mr_transform");
                }
            }
        }
        if cursor != packet.len() {
            return Err("trailing_root_pose_data");
        }
        if name == "root" {
            events.push(FaceEvent::RootPose {
                position,
                rotation: rotation.normalize(),
            });
        }
        return Ok(());
    }
    if address == "/VMC/Ext/Bone/Pos" {
        if tags != ",sfffffff" {
            return Err("invalid_bone_pose_types");
        }
        let vmc_name = read_osc_string(packet, &mut cursor)?;
        if vmc_name.len() > MAX_BLEND_NAME_BYTES {
            return Err("bone_name_too_long");
        }
        let Some(name) = crate::vmc_output::vrm_name_from_humanoid(vmc_name) else {
            return Ok(());
        };
        let mut position = Vec3::ZERO;
        for axis in [&mut position.x, &mut position.y, &mut position.z] {
            *axis = read_osc_f32(packet, &mut cursor)?;
            if !axis.is_finite() || axis.abs() > MAX_BONE_POSITION_METRES {
                return Err("invalid_bone_position");
            }
        }
        let x = read_osc_f32(packet, &mut cursor)?;
        let y = read_osc_f32(packet, &mut cursor)?;
        let z = read_osc_f32(packet, &mut cursor)?;
        let w = read_osc_f32(packet, &mut cursor)?;
        let rotation = Quat::from_xyzw(x, y, z, w);
        let rotation_length_squared = rotation.length_squared();
        if !rotation.is_finite()
            || !rotation_length_squared.is_finite()
            || !(MIN_BONE_ROTATION_LENGTH_SQUARED..=16.0).contains(&rotation_length_squared)
        {
            return Err("invalid_bone_rotation");
        }
        if cursor != packet.len() {
            return Err("trailing_bone_pose_data");
        }
        events.push(FaceEvent::BonePose {
            name,
            position,
            rotation: rotation.normalize(),
        });
        return Ok(());
    }
    if address != "/VMC/Ext/Blend/Val" {
        return Ok(());
    }
    if tags != ",sf" {
        return Err("invalid_blend_types");
    }
    let name = read_osc_string(packet, &mut cursor)?;
    if name.len() > MAX_BLEND_NAME_BYTES {
        return Err("blend_name_too_long");
    }
    let value = read_osc_f32(packet, &mut cursor)?;
    if cursor != packet.len() {
        return Err("trailing_blend_data");
    }
    if !value.is_finite() {
        return Err("non_finite_blend_value");
    }
    if let Some(channel) = FaceChannel::from_vmc_name(name) {
        events.push(FaceEvent::Blend(channel, value.clamp(0.0, 1.0)));
    }
    Ok(())
}

fn read_osc_i32(packet: &[u8], cursor: &mut usize) -> Result<i32, &'static str> {
    let end = cursor.checked_add(4).ok_or("osc_integer_overflow")?;
    let bytes: [u8; 4] = packet
        .get(*cursor..end)
        .ok_or("truncated_osc_integer")?
        .try_into()
        .map_err(|_| "truncated_osc_integer")?;
    *cursor = end;
    Ok(i32::from_be_bytes(bytes))
}

fn read_osc_f32(packet: &[u8], cursor: &mut usize) -> Result<f32, &'static str> {
    let end = cursor.checked_add(4).ok_or("osc_float_overflow")?;
    let bytes: [u8; 4] = packet
        .get(*cursor..end)
        .ok_or("truncated_osc_float")?
        .try_into()
        .map_err(|_| "truncated_osc_float")?;
    *cursor = end;
    Ok(f32::from_be_bytes(bytes))
}

fn read_osc_string<'a>(packet: &'a [u8], cursor: &mut usize) -> Result<&'a str, &'static str> {
    let remaining = packet.get(*cursor..).ok_or("invalid_string_cursor")?;
    let length = remaining
        .iter()
        .position(|byte| *byte == 0)
        .ok_or("unterminated_osc_string")?;
    let value = std::str::from_utf8(&remaining[..length]).map_err(|_| "invalid_osc_utf8")?;
    let unpadded_end = (*cursor)
        .checked_add(length + 1)
        .ok_or("string_length_overflow")?;
    let padded_end = unpadded_end
        .checked_add((4 - (unpadded_end % 4)) % 4)
        .ok_or("string_length_overflow")?;
    let padding = packet
        .get(unpadded_end..padded_end)
        .ok_or("truncated_osc_padding")?;
    if padding.iter().any(|byte| *byte != 0) {
        return Err("invalid_osc_padding");
    }
    *cursor = padded_end;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn osc_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(value.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    fn blend(name: &str, value: f32) -> Vec<u8> {
        let mut message = Vec::new();
        osc_string(&mut message, "/VMC/Ext/Blend/Val");
        osc_string(&mut message, ",sf");
        osc_string(&mut message, name);
        message.extend_from_slice(&value.to_be_bytes());
        message
    }

    fn apply() -> Vec<u8> {
        let mut message = Vec::new();
        osc_string(&mut message, "/VMC/Ext/Blend/Apply");
        osc_string(&mut message, ",");
        message
    }

    fn eye_target(enabled: i32, position: [f32; 3]) -> Vec<u8> {
        let mut message = Vec::new();
        osc_string(&mut message, "/VMC/Ext/Set/Eye");
        osc_string(&mut message, ",ifff");
        message.extend_from_slice(&enabled.to_be_bytes());
        for coordinate in position {
            message.extend_from_slice(&coordinate.to_be_bytes());
        }
        message
    }

    fn bone_pose(name: &str, position: [f32; 3], rotation: [f32; 4]) -> Vec<u8> {
        let mut message = Vec::new();
        osc_string(&mut message, "/VMC/Ext/Bone/Pos");
        osc_string(&mut message, ",sfffffff");
        osc_string(&mut message, name);
        for coordinate in position {
            message.extend_from_slice(&coordinate.to_be_bytes());
        }
        for component in rotation {
            message.extend_from_slice(&component.to_be_bytes());
        }
        message
    }

    fn bundle(elements: &[Vec<u8>]) -> Vec<u8> {
        let mut packet = b"#bundle\0".to_vec();
        packet.extend_from_slice(&1_u64.to_be_bytes());
        for element in elements {
            packet.extend_from_slice(&(element.len() as u32).to_be_bytes());
            packet.extend_from_slice(element);
        }
        packet
    }

    #[test]
    fn parses_vmc_face_frame_and_clamps_weights() {
        let packet = bundle(&[blend("Joy", 0.7), blend("A", 1.5), apply()]);
        assert_eq!(
            parse_datagram(&packet).unwrap(),
            vec![
                FaceEvent::Blend(FaceChannel::Happy, 0.7),
                FaceEvent::Blend(FaceChannel::A, 1.0),
                FaceEvent::Apply,
            ]
        );
    }

    #[test]
    fn maps_vmc_aliases_and_ignores_unrelated_channels() {
        let packet = bundle(&[
            blend("Sorrow", 0.2),
            blend("Fun", 0.3),
            blend("Blink_L", 0.4),
            blend("LookUp", 1.0),
            apply(),
        ]);
        assert_eq!(
            parse_datagram(&packet).unwrap(),
            vec![
                FaceEvent::Blend(FaceChannel::Sad, 0.2),
                FaceEvent::Blend(FaceChannel::Relaxed, 0.3),
                FaceEvent::Blend(FaceChannel::Blink, 0.4),
                FaceEvent::Apply,
            ]
        );
    }

    #[test]
    fn parses_vmc_28_head_relative_eye_target_and_bounds_coordinates() {
        assert_eq!(
            parse_datagram(&eye_target(1, [2.5, -3.0, 0.25])).unwrap(),
            vec![FaceEvent::EyeTarget {
                enabled: true,
                position: [2.0, -2.0, 0.25],
            }]
        );
    }

    #[test]
    fn parses_vmc_humanoid_bone_pose_and_normalizes_rotation() {
        let packet = bundle(&[
            bone_pose("LeftUpperArm", [0.25, -0.5, 0.75], [0.0, 0.0, 0.0, 2.0]),
            apply(),
        ]);
        assert_eq!(
            parse_datagram(&packet).unwrap(),
            vec![
                FaceEvent::BonePose {
                    name: "leftUpperArm",
                    position: Vec3::new(0.25, -0.5, 0.75),
                    rotation: Quat::IDENTITY,
                },
                FaceEvent::Apply,
            ]
        );
    }

    #[test]
    fn rejects_invalid_bone_pose_values_and_ignores_unknown_humanoids() {
        assert_eq!(
            parse_datagram(&bone_pose("Hips", [5.01, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])),
            Err("invalid_bone_position")
        );
        assert_eq!(
            parse_datagram(&bone_pose("Hips", [0.0; 3], [0.0, 0.0, 0.0, 0.0])),
            Err("invalid_bone_rotation")
        );
        assert_eq!(
            parse_datagram(&bone_pose(
                "Hips",
                [f32::INFINITY, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0]
            )),
            Err("invalid_bone_position")
        );
        assert!(
            parse_datagram(&bone_pose("UnknownTrackerNode", [0.0; 3], [0.0; 4]))
                .unwrap()
                .is_empty()
        );
        let mut wrong_types = Vec::new();
        osc_string(&mut wrong_types, "/VMC/Ext/Bone/Pos");
        osc_string(&mut wrong_types, ",sfffff");
        assert_eq!(parse_datagram(&wrong_types), Err("invalid_bone_pose_types"));
    }

    #[test]
    fn rejects_malformed_or_non_finite_eye_target_data() {
        let mut invalid_enable = eye_target(2, [0.0; 3]);
        assert_eq!(
            parse_datagram(&invalid_enable),
            Err("invalid_eye_target_enabled")
        );

        let non_finite = eye_target(1, [0.0, f32::NAN, 0.0]);
        assert_eq!(parse_datagram(&non_finite), Err("non_finite_eye_target"));

        let mut wrong_types = Vec::new();
        osc_string(&mut wrong_types, "/VMC/Ext/Set/Eye");
        osc_string(&mut wrong_types, ",ffff");
        assert_eq!(
            parse_datagram(&wrong_types),
            Err("invalid_eye_target_types")
        );

        invalid_enable.pop();
        assert!(parse_datagram(&invalid_enable).is_err());
    }

    #[test]
    fn eye_target_freshness_is_separate_from_face_and_can_be_disabled() {
        let source = "127.0.0.1:39540".parse().unwrap();
        let mut state = FaceFrameState::default();
        let parsed = parse_datagram(&eye_target(1, [0.1, 0.2, 0.3])).unwrap();
        assert!(!state.ingest(&parsed, source, 10.0));
        assert!(!state.is_fresh(10.1));
        assert_eq!(state.eye_target(10.5), Some([0.1, 0.2, 0.3]));
        assert_eq!(state.eye_target(10.500_001), None);
        assert_eq!(state.last_source(), Some(source));

        let disabled = parse_datagram(&eye_target(0, [0.0; 3])).unwrap();
        assert!(!state.ingest(&disabled, source, 10.2));
        assert_eq!(state.eye_target(10.2), None);
        state.clear();
        assert_eq!(state.eye_target(10.2), None);
    }

    #[test]
    fn maps_eye_target_from_head_rest_space_to_world_space() {
        let rest = GlobalTransform::from(
            bevy::prelude::Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)).with_rotation(
                bevy::prelude::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            ),
        );
        let target = eye_target_world(&rest, [0.0, 0.0, 1.0]);
        assert!((target - Vec3::new(2.0, 2.0, 3.0)).length() < 1.0e-5);
    }

    #[test]
    fn rejects_malformed_or_non_finite_blend_data_without_panicking() {
        assert_eq!(parse_datagram(&[]), Err("packet_size"));
        assert_eq!(
            parse_datagram(&vec![0; MAX_PACKET_BYTES + 1]),
            Err("packet_size")
        );
        assert!(parse_datagram(&blend("Joy", f32::NAN)).is_err());
        let mut truncated = blend("Joy", 0.5);
        truncated.pop();
        assert!(parse_datagram(&truncated).is_err());
        let mut bad_bundle = b"#bundle\0".to_vec();
        bad_bundle.extend_from_slice(&1_u64.to_be_bytes());
        bad_bundle.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(parse_datagram(&bad_bundle).is_err());
    }

    #[test]
    fn rejects_unbounded_bundle_nesting_and_message_count() {
        let mut nested = blend("Joy", 0.5);
        for _ in 0..=MAX_BUNDLE_DEPTH {
            nested = bundle(&[nested]);
        }
        assert!(parse_datagram(&nested).is_err());
        let many = vec![blend("Joy", 0.1); MAX_MESSAGES + 1];
        assert_eq!(parse_datagram(&bundle(&many)), Err("too_many_messages"));
    }

    #[test]
    fn face_state_commits_only_complete_frames_and_expires_stale_data() {
        let source = "127.0.0.1:39540".parse().unwrap();
        let mut state = FaceFrameState::default();
        assert!(!state.ingest(&[FaceEvent::Blend(FaceChannel::Happy, 0.8)], source, 10.0));
        assert_eq!(state.weight(FaceChannel::Happy), 0.0);
        assert!(state.ingest(&[FaceEvent::Apply], source, 10.0));
        assert_eq!(state.weight(FaceChannel::Happy), 0.8);
        assert_eq!(state.last_source(), Some(source));
        assert_eq!(state.received_frames(), 1);
        assert!(state.is_fresh(10.5));
        assert!(!state.is_fresh(10.500_001));
        state.clear();
        assert_eq!(state.weight(FaceChannel::Happy), 0.0);
        assert!(!state.is_fresh(10.1));
    }

    #[test]
    fn face_state_drops_disabled_channels_and_quiet_frame_history() {
        let source = "127.0.0.1:39540".parse().unwrap();
        let mut state = FaceFrameState::default();
        let batch = [
            FaceEvent::Blend(FaceChannel::Happy, 0.6),
            FaceEvent::Apply,
            FaceEvent::EyeTarget { enabled: true, position: [0.1; 3] },
            FaceEvent::RootPose { position: Vec3::Y, rotation: Quat::IDENTITY },
            FaceEvent::BonePose { name: "hips", position: Vec3::Y, rotation: Quat::IDENTITY },
        ];
        assert!(state.ingest(&batch, source, 10.0));
        let only_root = InputChannels { face: false, bones: false, root: true };
        state.maintain_channels(only_root, 10.1);
        assert!(!state.is_fresh(10.1));
        assert!(state.eye_target(10.1).is_none() && state.bone_poses(10.1).is_none());
        assert!(state.root_pose(10.1).is_some());
        assert!(!state.ingest_datagram(&batch, source, 10.2, only_root));
        assert!(!state.ingest(&[FaceEvent::Apply], source, 10.3));
        assert!(state.eye_target(10.3).is_none() && state.bone_poses(10.3).is_none());
        assert_eq!(state.weight(FaceChannel::Happy), 0.0);
        let only_face = InputChannels { face: true, bones: false, root: false };
        assert!(state.ingest_datagram(&batch, source, 10.4, only_face));
        assert!(state.root_pose(10.4).is_none());
    }

    #[test]
    fn face_state_pending_weights_expire_from_first_blend() {
        let source = "127.0.0.1:39540".parse().unwrap();
        let mut state = FaceFrameState::default();
        let blend = FaceEvent::Blend(FaceChannel::Happy, 0.5);
        state.ingest(&[blend], source, 1.0);
        state.ingest(&[blend], source, 1.4);
        assert!(!state.ingest(&[FaceEvent::Apply], source, 1.51));
        state.ingest(&[blend], source, 2.0);
        assert!(!state.ingest(&[FaceEvent::Apply], source, 1.9));
        state.ingest(&[blend], source, 3.0);
        assert!(state.ingest(&[FaceEvent::Apply], source, 3.5));
    }

    #[test]
    fn face_state_isolates_sender_and_does_not_use_status_for_calibration() {
        let first = "127.0.0.1:39540".parse().unwrap();
        let second = "127.0.0.1:39541".parse().unwrap();
        let mut input = VmcFaceInputRuntime { bind_address: Some(first), ..Default::default() };
        let mut settings = AppSettings::default();
        settings.vmc_face_input_enabled = true;
        settings.vmc_face_input_host = "127.0.0.1".into();
        settings.vmc_face_input_port = 39540;
        let blend = FaceEvent::Blend(FaceChannel::Happy, 0.5);
        input.face.ingest(&[blend, FaceEvent::BonePose { name: "hips", position: Vec3::Y, rotation: Quat::IDENTITY }], first, 1.0);
        assert!(!input.face.ingest(&[FaceEvent::Apply], second, 1.1));
        assert!(input.face.ingest(&[blend, FaceEvent::Apply], second, 1.2));
        assert!(input.face.bone_poses(1.3).is_none());
        assert!(input.can_calibrate(&settings, 1.3));
        assert!(!input.can_calibrate(&settings, 1.8));
        settings.vmc_face_input_port += 1;
        assert!(!input.can_calibrate(&settings, 1.3));
        settings.vmc_face_input_port -= 1;
        settings.vmc_face_input_enabled = false;
        assert!(!input.can_calibrate(&settings, 1.3));
    }

    #[test]
    fn body_only_apply_does_not_refresh_or_zero_face_tracking() {
        let source = "127.0.0.1:39540".parse().unwrap();
        let mut state = FaceFrameState::default();
        let body_packet = bundle(&[
            bone_pose("Hips", [0.0, 0.9, 0.0], [0.0, 0.0, 0.0, 1.0]),
            apply(),
        ]);
        let body_events = parse_datagram(&body_packet).unwrap();
        assert!(!state.ingest(&body_events, source, 10.0));
        assert!(!state.is_fresh(10.0));
        let bones: Vec<_> = state.bone_poses(10.0).unwrap().collect();
        assert_eq!(bones.len(), 1);
        assert_eq!(bones[0].name, "hips");
        assert!(state.bone_poses(10.5).is_some());
        assert!(state.bone_poses(10.500_001).is_none());

        let face_packet = bundle(&[blend("Joy", 0.6), apply()]);
        assert!(state.ingest(&parse_datagram(&face_packet).unwrap(), source, 10.6));
        assert_eq!(state.weight(FaceChannel::Happy), 0.6);
    }

    #[test]
    fn neutral_baseline_calibration_removes_idle_weight_and_preserves_range() {
        assert_eq!(calibrated_weight(0.2, 0.2), 0.0);
        assert!((calibrated_weight(0.6, 0.2) - 0.5).abs() < 1.0e-6);
        assert_eq!(calibrated_weight(1.0, 0.2), 1.0);
        assert_eq!(calibrated_weight(0.2, 0.99), 0.0);
        assert_eq!(calibrated_weight(f32::NAN, 0.1), 0.0);
        assert_eq!(calibrated_weight(0.4, f32::NAN), 0.4);
    }
}

#[derive(Resource)]
pub(super) struct VmcFaceInputRuntime {
    pub(super) socket: Option<std::net::UdpSocket>,
    pub(super) bind_address: Option<std::net::SocketAddr>,
    pub(super) face: FaceFrameState,
    pub(super) bone_outputs: HashMap<Entity, Transform>,
    pub(super) bone_tracking_count: usize,
    pub(super) bone_recovering_count: usize,
    pub(super) bone_lookup_stats: VmcBoneLookupStats,
    pub(super) bone_lookup_root_generation: u64,
    pub(super) malformed_packets: u64,
    pub(super) status: String,
}

#[derive(Default)]
pub(super) struct VmcBoneLookupStats {
    pub(super) positive_cache_hits: u64,
    pub(super) negative_cache_hits: u64,
    pub(super) recursive_searches: u64,
    pub(super) successful_searches: u64,
    pub(super) confirmed_absent_names: u64,
}

#[derive(Default)]
pub(super) struct VmcBoneEntityCache {
    root: Option<Entity>,
    entities: HashMap<&'static str, Option<Entity>>,
}

impl Default for VmcFaceInputRuntime {
    fn default() -> Self {
        Self {
            socket: None,
            bind_address: None,
            face: FaceFrameState::default(),
            bone_outputs: HashMap::new(),
            bone_tracking_count: 0,
            bone_recovering_count: 0,
            bone_lookup_stats: VmcBoneLookupStats::default(),
            bone_lookup_root_generation: 0,
            malformed_packets: 0,
            status: "VMC顔入力停止".to_owned(),
        }
    }
}

impl VmcFaceInputRuntime {
    pub(super) fn can_calibrate(&self, settings: &AppSettings, now: f64) -> bool {
        settings.vmc_face_input_enabled
            && self.face.is_fresh(now)
            && self.bind_address.is_some_and(|address| {
                address.port() == settings.vmc_face_input_port
                    && Some(address.ip()) == settings.vmc_face_input_host.parse().ok()
            })
    }
}

pub(super) fn receive_vmc_face_tracking(
    time: Res<Time>,
    settings: Res<AppSettings>,
    mut runtime: ResMut<VmcFaceInputRuntime>,
) {
    if !settings.vmc_face_input_enabled
        && !settings.vmc_bone_input_enabled
        && !settings.vmc_root_input_enabled
    {
        runtime.socket = None;
        runtime.face.clear();
        runtime.bind_address = None;
        runtime.status = "VMC入力停止".to_owned();
        return;
    }
    let channels = InputChannels {
        face: settings.vmc_face_input_enabled,
        bones: settings.vmc_bone_input_enabled,
        root: settings.vmc_root_input_enabled,
    };
    runtime.face.maintain_channels(channels, time.elapsed_secs_f64());

    let host = match settings.vmc_face_input_host.parse::<std::net::IpAddr>() {
        Ok(host) => host,
        Err(_) => {
            runtime.socket = None;
            runtime.bind_address = None;
            runtime.face.clear();
            runtime.status = "VMC顔入力hostはIPアドレスで指定してください".to_owned();
            return;
        }
    };
    if settings.vmc_face_input_port == 0 {
        runtime.socket = None;
        runtime.bind_address = None;
        runtime.face.clear();
        runtime.status = "VMC顔入力portは1以上で指定してください".to_owned();
        return;
    }
    let bind_address = std::net::SocketAddr::new(host, settings.vmc_face_input_port);
    if runtime.bind_address != Some(bind_address) || runtime.socket.is_none() {
        runtime.socket = match std::net::UdpSocket::bind(bind_address) {
            Ok(socket) => match socket.set_nonblocking(true) {
                Ok(()) => Some(socket),
                Err(error) => {
                    runtime.status = format!(
                        "VMC顔入力ソケットを非ブロッキングにできません: {:?}",
                        error.kind()
                    );
                    None
                }
            },
            Err(error) => {
                runtime.status = format!("VMC顔入力を開始できません: {:?}", error.kind());
                None
            }
        };
        runtime.bind_address = runtime.socket.as_ref().map(|_| bind_address);
        runtime.face.clear();
        if runtime.socket.is_none() {
            return;
        }
    }

    let now = time.elapsed_secs_f64();
    let mut buffer = [0_u8; 8 * 1024];
    let mut received = 0;
    for _ in 0..8 {
        let result = match runtime.socket.as_ref() {
            Some(socket) => socket.recv_from(&mut buffer),
            None => return,
        };
        match result {
            Ok((length, source)) => {
                received += 1;
                match parse_datagram(&buffer[..length]) {
                    Ok(events) => {
                        runtime.face.ingest_datagram(
                            &events,
                            source,
                            now,
                            channels,
                        );
                    }
                    Err(_) => {
                        runtime.malformed_packets = runtime.malformed_packets.saturating_add(1);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                runtime.socket = None;
                runtime.bind_address = None;
                runtime.face.clear();
                runtime.status = format!("VMC顔入力の受信を停止しました: {:?}", error.kind());
                return;
            }
        }
    }

    if settings.vmc_face_input_enabled && runtime.face.is_fresh(now) {
        runtime.status = format!(
            "VMC顔入力中 · {} · frame {}{}",
            runtime
                .face
                .last_source()
                .map_or_else(|| "送信元不明".to_owned(), |source| source.to_string()),
            runtime.face.received_frames(),
            if runtime.malformed_packets > 0 {
                format!(" · 不正packet {}", runtime.malformed_packets)
            } else {
                String::new()
            }
        );
    } else if settings.vmc_root_input_enabled && runtime.face.root_pose(now).is_some() {
        runtime.status = format!(
            "VMCモデルroot入力中 · {}",
            runtime
                .face
                .last_source()
                .map_or_else(|| "送信元不明".to_owned(), |source| source.to_string())
        );
    } else if settings.vmc_bone_input_enabled && runtime.face.bone_poses(now).is_some() {
        runtime.status = format!(
            "VMC姿勢入力中 · {} · bones {}{}",
            runtime
                .face
                .last_source()
                .map_or_else(|| "送信元不明".to_owned(), |source| source.to_string()),
            runtime
                .face
                .bone_poses(now)
                .map_or(0, |poses| poses.count()),
            if runtime.malformed_packets > 0 {
                format!(" · 不正packet {}", runtime.malformed_packets)
            } else {
                String::new()
            }
        );
    } else if settings.vmc_face_input_enabled && runtime.face.eye_target(now).is_some() {
        runtime.status = format!(
            "VMC視線入力中 · {}",
            runtime
                .face
                .last_source()
                .map_or_else(|| "送信元不明".to_owned(), |source| source.to_string())
        );
    } else if received > 0 {
        runtime.status = format!(
            "VMC入力待機 · {bind_address} · 完全な入力frameを待っています · 不正packet {}",
            runtime.malformed_packets
        );
    } else {
        runtime.status = format!(
            "VMC入力待機 · {bind_address} · frame {} · 不正packet {}",
            runtime.face.received_frames(),
            runtime.malformed_packets
        );
    }
}

/// Apply fresh VMC Humanoid poses after animation and gaze, before transform
/// propagation and Spring Bone. The sender's local pose is intended for a
/// matching avatar skeleton; absent VRM bones are ignored.
pub(super) fn apply_vmc_bone_tracking(
    settings: Res<AppSettings>,
    time: Res<Time>,
    avatar: Res<AvatarState>,
    mut runtime: ResMut<VmcFaceInputRuntime>,
    mut target_bones: Local<HashMap<Entity, BonePose>>,
    mut bone_entities: Local<VmcBoneEntityCache>,
    child_searcher: ChildSearcher,
    initialized_roots: Query<(), With<Initialized>>,
    mut transforms: Query<(&mut Transform, Option<&RestTransform>)>,
) {
    let runtime = &mut *runtime;
    let now = time.elapsed_secs_f64();
    let vrm_root = avatar.entities.last().copied();
    if bone_entities.root != vrm_root {
        bone_entities.root = vrm_root;
        bone_entities.entities.clear();
        runtime.bone_lookup_root_generation = runtime.bone_lookup_root_generation.saturating_add(1);
        runtime.bone_lookup_stats = VmcBoneLookupStats::default();
    }
    target_bones.clear();
    if settings.vmc_bone_input_enabled {
        let face = &runtime.face;
        let stats = &mut runtime.bone_lookup_stats;
        if let (Some(poses), Some(vrm_root)) = (face.bone_poses(now), vrm_root) {
            let root_initialized = initialized_roots.contains(vrm_root);
            for pose in poses {
                let cached = bone_entities.entities.get(pose.name).copied();
                let cached_entity = match cached {
                    Some(Some(entity))
                        if transforms.get(entity).is_ok_and(|(_, rest)| rest.is_some()) =>
                    {
                        stats.positive_cache_hits = stats.positive_cache_hits.saturating_add(1);
                        Some(entity)
                    }
                    Some(None) => {
                        stats.negative_cache_hits = stats.negative_cache_hits.saturating_add(1);
                        continue;
                    }
                    Some(Some(_)) => {
                        bone_entities.entities.remove(pose.name);
                        None
                    }
                    None => None,
                };
                let entity = cached_entity.or_else(|| {
                    let bone = VrmBone::from(pose.name);
                    stats.recursive_searches = stats.recursive_searches.saturating_add(1);
                    let found = child_searcher.find_by_bone_name(vrm_root, &bone);
                    if let Some(entity) = found {
                        if transforms.get(entity).is_ok_and(|(_, rest)| rest.is_some()) {
                            bone_entities.entities.insert(pose.name, Some(entity));
                            stats.successful_searches = stats.successful_searches.saturating_add(1);
                            Some(entity)
                        } else {
                            None
                        }
                    } else {
                        if root_initialized {
                            bone_entities.entities.insert(pose.name, None);
                            stats.confirmed_absent_names =
                                stats.confirmed_absent_names.saturating_add(1);
                        }
                        None
                    }
                });
                let Some(entity) = entity else {
                    continue;
                };
                target_bones.insert(entity, *pose);
            }
        }
    }

    let smoothing_hz = settings.vmc_bone_smoothing_hz.clamp(1.0, 60.0);
    let blend = (1.0 - (-smoothing_hz * time.delta_secs()).exp()).clamp(0.0, 1.0);

    // Return previously driven bones to their rest pose without constructing
    // a temporary union HashSet on every Update.
    let mut recovering_count = 0;
    runtime.bone_outputs.retain(|entity, current| {
        if target_bones.contains_key(entity) {
            return matches!(transforms.get_mut(*entity), Ok((_, Some(_))));
        }
        let Ok((mut transform, Some(rest))) = transforms.get_mut(*entity) else {
            return false;
        };
        let next = Transform {
            translation: current.translation.lerp(rest.0.translation, blend),
            rotation: current.rotation.slerp(rest.0.rotation, blend).normalize(),
            scale: current.scale.lerp(rest.0.scale, blend),
        };
        *transform = next;

        if next.translation.distance_squared(rest.0.translation) <= 1.0e-8
            && next.rotation.angle_between(rest.0.rotation) <= 1.0e-4
            && next.scale.distance_squared(rest.0.scale) <= 1.0e-8
        {
            false
        } else {
            recovering_count += 1;
            *current = next;
            true
        }
    });

    let mut tracking_count = 0;
    for (&entity, pose) in &*target_bones {
        let Ok((mut transform, Some(rest))) = transforms.get_mut(entity) else {
            continue;
        };
        let target = Transform {
            translation: pose.position,
            rotation: pose.rotation,
            scale: rest.0.scale,
        };
        let current = runtime
            .bone_outputs
            .get(&entity)
            .copied()
            .unwrap_or(*transform);
        let next = Transform {
            translation: current.translation.lerp(target.translation, blend),
            rotation: current.rotation.slerp(target.rotation, blend).normalize(),
            scale: current.scale.lerp(target.scale, blend),
        };
        *transform = next;
        runtime.bone_outputs.insert(entity, next);
        tracking_count += 1;
    }
    runtime.bone_tracking_count = tracking_count;
    runtime.bone_recovering_count = recovering_count;
}

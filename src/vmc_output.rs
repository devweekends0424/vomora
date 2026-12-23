//! Minimal OSC/VMC performer output for sharing the active VRM pose with
//! VMC-compatible applications. Network transmission is opt-in in the UI.

use bevy::prelude::{Quat, Vec3};
use std::net::{SocketAddr, UdpSocket};

pub struct VmcBonePose<'a> {
    pub name: &'a str,
    pub translation: Vec3,
    pub rotation: Quat,
}

pub struct VmcBlendWeight<'a> {
    pub name: &'a str,
    pub value: f32,
}

/// Only aliases already emitted by the legacy VMC sender. The input is the
/// resolved VRM expression weight, never a model-defined name on the wire.
pub(super) fn effective_face_weights(
    mut read: impl FnMut(&str) -> Option<f32>,
) -> [VmcBlendWeight<'static>; 12] {
    const MAP: [(&str, &str); 12] = [
        ("Joy", "happy"), ("Angry", "angry"), ("Sorrow", "sad"), ("Fun", "relaxed"),
        ("Surprised", "surprised"), ("Blink_L", "blinkLeft"), ("Blink_R", "blinkRight"),
        ("A", "aa"), ("I", "ih"), ("U", "ou"), ("E", "ee"), ("O", "oh"),
    ];
    let finite = |weight: Option<f32>| weight.filter(|x| x.is_finite())
        .map_or(0.0, |x| x.clamp(0.0, 1.0));
    let shared_blink = finite(read("blink"));
    MAP.map(|(name, source)| {
        let mut value = finite(read(source));
        if matches!(name, "Blink_L" | "Blink_R") {
            value = value.max(shared_blink);
        }
        VmcBlendWeight { name, value }
    })
}

pub(super) fn effective_face_allowed(output: bool, opted_in: bool, vmc_face_input: bool) -> bool {
    output && opted_in && !vmc_face_input
}

/// Normalize a finite, non-degenerate quaternion before sending it to a VMC
/// receiver. Invalid values are rejected instead of being serialized as OSC.
pub fn normalized_quaternion(rotation: Quat) -> Option<Quat> {
    if !rotation.is_finite() {
        return None;
    }
    let length_squared = rotation.length_squared();
    if !length_squared.is_finite() || length_squared <= f32::EPSILON {
        return None;
    }
    let normalized = rotation.normalize();
    normalized.is_finite().then_some(normalized)
}

pub fn humanoid_name(vrm_name: &str) -> Option<&'static str> {
    Some(match vrm_name {
        "hips" => "Hips",
        "spine" => "Spine",
        "chest" => "Chest",
        "upperChest" => "UpperChest",
        "neck" => "Neck",
        "head" => "Head",
        "leftEye" => "LeftEye",
        "rightEye" => "RightEye",
        "jaw" => "Jaw",
        "leftShoulder" => "LeftShoulder",
        "leftUpperArm" => "LeftUpperArm",
        "leftLowerArm" => "LeftLowerArm",
        "leftHand" => "LeftHand",
        "rightShoulder" => "RightShoulder",
        "rightUpperArm" => "RightUpperArm",
        "rightLowerArm" => "RightLowerArm",
        "rightHand" => "RightHand",
        "leftUpperLeg" => "LeftUpperLeg",
        "leftLowerLeg" => "LeftLowerLeg",
        "leftFoot" => "LeftFoot",
        "leftToes" => "LeftToes",
        "rightUpperLeg" => "RightUpperLeg",
        "rightLowerLeg" => "RightLowerLeg",
        "rightFoot" => "RightFoot",
        "rightToes" => "RightToes",
        "leftThumbMetacarpal" => "LeftThumbMetacarpal",
        "leftThumbProximal" => "LeftThumbProximal",
        "leftThumbDistal" => "LeftThumbDistal",
        "leftIndexProximal" => "LeftIndexProximal",
        "leftIndexIntermediate" => "LeftIndexIntermediate",
        "leftIndexDistal" => "LeftIndexDistal",
        "leftMiddleProximal" => "LeftMiddleProximal",
        "leftMiddleIntermediate" => "LeftMiddleIntermediate",
        "leftMiddleDistal" => "LeftMiddleDistal",
        "leftRingProximal" => "LeftRingProximal",
        "leftRingIntermediate" => "LeftRingIntermediate",
        "leftRingDistal" => "LeftRingDistal",
        "leftLittleProximal" => "LeftLittleProximal",
        "leftLittleIntermediate" => "LeftLittleIntermediate",
        "leftLittleDistal" => "LeftLittleDistal",
        "rightThumbMetacarpal" => "RightThumbMetacarpal",
        "rightThumbProximal" => "RightThumbProximal",
        "rightThumbDistal" => "RightThumbDistal",
        "rightIndexProximal" => "RightIndexProximal",
        "rightIndexIntermediate" => "RightIndexIntermediate",
        "rightIndexDistal" => "RightIndexDistal",
        "rightMiddleProximal" => "RightMiddleProximal",
        "rightMiddleIntermediate" => "RightMiddleIntermediate",
        "rightMiddleDistal" => "RightMiddleDistal",
        "rightRingProximal" => "RightRingProximal",
        "rightRingIntermediate" => "RightRingIntermediate",
        "rightRingDistal" => "RightRingDistal",
        "rightLittleProximal" => "RightLittleProximal",
        "rightLittleIntermediate" => "RightLittleIntermediate",
        "rightLittleDistal" => "RightLittleDistal",
        _ => return None,
    })
}

/// Resolve a VMC/Unity HumanBodyBones name to the matching VRM humanoid name.
/// Keeping the accepted names aligned with the output mapping avoids applying
/// unrecognized OSC names to arbitrary scene nodes.
pub fn vrm_name_from_humanoid(vmc_bone_name: &str) -> Option<&'static str> {
    const VRM_BONES: &[&str] = &[
        "hips",
        "spine",
        "chest",
        "upperChest",
        "neck",
        "head",
        "leftEye",
        "rightEye",
        "jaw",
        "leftShoulder",
        "leftUpperArm",
        "leftLowerArm",
        "leftHand",
        "rightShoulder",
        "rightUpperArm",
        "rightLowerArm",
        "rightHand",
        "leftUpperLeg",
        "leftLowerLeg",
        "leftFoot",
        "leftToes",
        "rightUpperLeg",
        "rightLowerLeg",
        "rightFoot",
        "rightToes",
        "leftThumbMetacarpal",
        "leftThumbProximal",
        "leftThumbDistal",
        "leftIndexProximal",
        "leftIndexIntermediate",
        "leftIndexDistal",
        "leftMiddleProximal",
        "leftMiddleIntermediate",
        "leftMiddleDistal",
        "leftRingProximal",
        "leftRingIntermediate",
        "leftRingDistal",
        "leftLittleProximal",
        "leftLittleIntermediate",
        "leftLittleDistal",
        "rightThumbMetacarpal",
        "rightThumbProximal",
        "rightThumbDistal",
        "rightIndexProximal",
        "rightIndexIntermediate",
        "rightIndexDistal",
        "rightMiddleProximal",
        "rightMiddleIntermediate",
        "rightMiddleDistal",
        "rightRingProximal",
        "rightRingIntermediate",
        "rightRingDistal",
        "rightLittleProximal",
        "rightLittleIntermediate",
        "rightLittleDistal",
    ];
    VRM_BONES
        .iter()
        .copied()
        .find(|name| humanoid_name(name) == Some(vmc_bone_name))
}

/// Encode one OSC bundle containing pose and VRM 0-compatible blend values.
pub fn encode_frame<'a>(
    elapsed_seconds: f32,
    root_position: Vec3,
    root_rotation: Quat,
    bones: impl IntoIterator<Item = VmcBonePose<'a>>,
    blend_weights: impl IntoIterator<Item = VmcBlendWeight<'a>>,
) -> Vec<u8> {
    if !root_position.is_finite() {
        return Vec::new();
    }
    let Some(root_rotation) = normalized_quaternion(root_rotation) else {
        return Vec::new();
    };
    let mut elements = Vec::new();
    elements.push(message(
        "/VMC/Ext/T",
        "f",
        &[OscArg::Float(if elapsed_seconds.is_finite() {
            elapsed_seconds.max(0.0)
        } else {
            0.0
        })],
    ));
    elements.push(message("/VMC/Ext/OK", "i", &[OscArg::Int(1)]));
    elements.push(pose_message(
        "/VMC/Ext/Root/Pos",
        "root",
        root_position,
        root_rotation,
    ));
    for bone in bones {
        let Some(name) = humanoid_name(bone.name) else {
            continue;
        };
        if !bone.translation.is_finite() {
            continue;
        }
        let Some(rotation) = normalized_quaternion(bone.rotation) else {
            continue;
        };
        elements.push(pose_message(
            "/VMC/Ext/Bone/Pos",
            name,
            bone.translation,
            rotation,
        ));
    }
    for blend in blend_weights {
        if !blend.value.is_finite() {
            continue;
        }
        elements.push(message(
            "/VMC/Ext/Blend/Val",
            "sf",
            &[
                OscArg::String(blend.name),
                OscArg::Float(blend.value.clamp(0.0, 1.0)),
            ],
        ));
    }
    elements.push(message("/VMC/Ext/Blend/Apply", "", &[]));

    let mut bundle = b"#bundle\0".to_vec();
    bundle.extend_from_slice(&1_u64.to_be_bytes()); // OSC immediate timetag
    for element in elements {
        bundle.extend_from_slice(&(element.len() as u32).to_be_bytes());
        bundle.extend_from_slice(&element);
    }
    bundle
}

pub fn send(socket: &UdpSocket, destination: SocketAddr, packet: &[u8]) -> std::io::Result<usize> {
    socket.send_to(packet, destination)
}

fn pose_message(address: &str, name: &str, position: Vec3, rotation: Quat) -> Vec<u8> {
    let args = [
        OscArg::String(name),
        OscArg::Float(position.x),
        OscArg::Float(position.y),
        OscArg::Float(position.z),
        OscArg::Float(rotation.x),
        OscArg::Float(rotation.y),
        OscArg::Float(rotation.z),
        OscArg::Float(rotation.w),
    ];
    message(address, "sfffffff", &args)
}

enum OscArg<'a> {
    String(&'a str),
    Float(f32),
    Int(i32),
}

fn message(address: &str, tags: &str, args: &[OscArg<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    push_osc_string(&mut out, address);
    push_osc_string(&mut out, &format!(",{tags}"));
    for argument in args {
        match argument {
            OscArg::String(value) => push_osc_string(&mut out, value),
            OscArg::Float(value) => out.extend_from_slice(&value.to_be_bytes()),
            OscArg::Int(value) => out.extend_from_slice(&value.to_be_bytes()),
        }
    }
    out
}

fn push_osc_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::{Quat, Vec3};

    fn bundle_messages(packet: &[u8]) -> Vec<&[u8]> {
        assert!(packet.starts_with(b"#bundle\0"));
        assert_eq!(&packet[8..16], &1_u64.to_be_bytes());

        let mut messages = Vec::new();
        let mut cursor = 16;
        while cursor < packet.len() {
            let size = u32::from_be_bytes(packet[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;
            messages.push(&packet[cursor..cursor + size]);
            cursor += size;
        }
        assert_eq!(cursor, packet.len());
        messages
    }

    fn osc_string<'a>(packet: &'a [u8], cursor: &mut usize) -> &'a str {
        let start = *cursor;
        let length = packet[start..]
            .iter()
            .position(|byte| *byte == 0)
            .expect("NUL-terminated OSC string");
        let value = std::str::from_utf8(&packet[start..start + length]).unwrap();
        *cursor = (start + length + 4) & !3;
        value
    }

    fn message_header(packet: &[u8]) -> (String, String, usize) {
        let mut cursor = 0;
        let address = osc_string(packet, &mut cursor).to_owned();
        let tags = osc_string(packet, &mut cursor).to_owned();
        (address, tags, cursor)
    }

    #[test]
    fn osc_vmc_frame_has_pose_blend_and_apply_in_protocol_order() {
        let packet = encode_frame(
            2.5,
            Vec3::new(1.0, 2.0, 3.0),
            Quat::IDENTITY,
            [
                VmcBonePose {
                    name: "hips",
                    translation: Vec3::new(0.1, 0.2, 0.3),
                    rotation: Quat::IDENTITY,
                },
                VmcBonePose {
                    name: "not_a_vrm_humanoid_bone",
                    translation: Vec3::ZERO,
                    rotation: Quat::IDENTITY,
                },
            ],
            [
                VmcBlendWeight {
                    name: "Joy",
                    value: 1.5,
                },
                VmcBlendWeight {
                    name: "A",
                    value: -0.2,
                },
                VmcBlendWeight {
                    name: "Invalid",
                    value: f32::NAN,
                },
            ],
        );
        let messages = bundle_messages(&packet);
        let headers = messages
            .iter()
            .map(|message| {
                let (address, tags, _) = message_header(message);
                (address, tags)
            })
            .collect::<Vec<_>>();

        assert_eq!(
            headers,
            [
                ("/VMC/Ext/T".to_owned(), ",f".to_owned()),
                ("/VMC/Ext/OK".to_owned(), ",i".to_owned()),
                ("/VMC/Ext/Root/Pos".to_owned(), ",sfffffff".to_owned()),
                ("/VMC/Ext/Bone/Pos".to_owned(), ",sfffffff".to_owned()),
                ("/VMC/Ext/Blend/Val".to_owned(), ",sf".to_owned()),
                ("/VMC/Ext/Blend/Val".to_owned(), ",sf".to_owned()),
                ("/VMC/Ext/Blend/Apply".to_owned(), ",".to_owned()),
            ]
        );

        let (address, tags, mut cursor) = message_header(messages[4]);
        assert_eq!(
            (address.as_str(), tags.as_str()),
            ("/VMC/Ext/Blend/Val", ",sf")
        );
        assert_eq!(osc_string(messages[4], &mut cursor), "Joy");
        assert_eq!(
            f32::from_be_bytes(messages[4][cursor..cursor + 4].try_into().unwrap()),
            1.0
        );

        let (_, _, mut cursor) = message_header(messages[5]);
        assert_eq!(osc_string(messages[5], &mut cursor), "A");
        assert_eq!(
            f32::from_be_bytes(messages[5][cursor..cursor + 4].try_into().unwrap()),
            0.0
        );
    }

    #[test]
    fn sender_delivers_encoded_frame_to_loopback_receiver() {
        let receiver = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let destination = receiver.local_addr().unwrap();
        let sender = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let packet = encode_frame(
            0.0,
            Vec3::ZERO,
            Quat::IDENTITY,
            std::iter::empty::<VmcBonePose<'_>>(),
            std::iter::empty::<VmcBlendWeight<'_>>(),
        );

        assert_eq!(send(&sender, destination, &packet).unwrap(), packet.len());
        let mut received = vec![0; 2048];
        let count = receiver.recv(&mut received).unwrap();
        assert_eq!(&received[..count], packet);
    }
}

#[cfg(test)]
mod effective_tests {
    use super::*;

    #[test]
    fn effective_output_is_opt_in_and_never_replays_received_face_weights() {
        assert!(!effective_face_allowed(false, true, false));
        assert!(!effective_face_allowed(true, false, false));
        assert!(!effective_face_allowed(true, true, true));
        assert!(effective_face_allowed(true, true, false));
    }

    #[test]
    fn effective_weights_only_read_allowlisted_names_and_keep_zeroes() {
        let result = effective_face_weights(|source| match source {
            "happy" => Some(0.7),
            "blink" => Some(0.3),
            "blinkRight" => Some(0.8),
            "aa" => Some(f32::NAN),
            "oh" => Some(8.0),
            "angry" | "sad" | "relaxed" | "surprised" | "blinkLeft" | "ih" | "ou" | "ee" => None,
            _ => panic!("unexpected source"),
        });
        assert_eq!(result.len(), 12);
        let value = |name| result.iter().find(|w| w.name == name).unwrap().value;
        assert_eq!(value("Joy"), 0.7);
        assert_eq!(value("Blink_L"), 0.3);
        assert_eq!(value("Blink_R"), 0.8);
        assert_eq!(value("A"), 0.0);
        assert_eq!(value("O"), 1.0);
    }
}

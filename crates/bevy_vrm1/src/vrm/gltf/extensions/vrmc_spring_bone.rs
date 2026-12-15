use bevy::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct VRMCSpringBone {
    /// Represents the specification version of the `VRMC_springBone` extension.
    #[serde(rename = "specVersion")]
    pub spec_version: String,

    /// [Collider]
    #[serde(default)]
    pub colliders: Vec<Collider>,

    /// [`ColliderGroup`]
    #[serde(rename = "colliderGroups", default)]
    pub collider_groups: Vec<ColliderGroup>,

    /// [Spring]
    #[serde(default)]
    pub springs: Vec<Spring>,
}

impl VRMCSpringBone {
    pub fn all_joints(&self) -> Vec<SpringJoint> {
        self.springs
            .iter()
            .flat_map(|spring| spring.joints.clone())
            .collect()
    }

    pub fn spring_colliders(
        &self,
        collider_group_indices: &[usize],
    ) -> Vec<Collider> {
        collider_group_indices
            .iter()
            .filter_map(|index| self.collider_groups.get(*index))
            .flat_map(|group| group.colliders.iter())
            .filter_map(|index| usize::try_from(*index).ok())
            .filter_map(|index| self.colliders.get(index).cloned())
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
pub struct ColliderGroup {
    /// Group name
    pub name: Option<String>,

    /// The list of colliders belonging to this group.
    /// Each value is an index of `VRMCSpringBone::colliders`.
    pub colliders: Vec<u64>,
}

/// Represents the collision detection for spring bone.
/// It consists of the target node index and the collider shape.
#[derive(Serialize, Deserialize, Debug, Copy, Clone)]
pub struct Collider {
    pub node: usize,
    pub shape: ColliderShape,
}

#[derive(Serialize, Deserialize)]
pub struct Spring {
    /// Spring name
    pub name: String,

    /// The list of joints that make up the springBone.
    pub joints: Vec<SpringJoint>,

    /// Each value is an index of `VRMCSpringBone::colliderGroups`.
    #[serde(rename = "colliderGroups")]
    pub collider_groups: Option<Vec<usize>>,

    pub center: Option<usize>,
}

/// The node of a single glTF with spring bone settings.
#[derive(Serialize, Deserialize, Copy, Clone, Debug)]
pub struct SpringJoint {
    pub node: usize,
    #[serde(rename = "dragForce")]
    pub drag_force: Option<f32>,
    #[serde(rename = "gravityDir")]
    pub gravity_dir: Option<[f32; 3]>,
    #[serde(rename = "gravityPower")]
    pub gravity_power: Option<f32>,
    #[serde(rename = "hitRadius")]
    pub hit_radius: Option<f32>,
    pub stiffness: Option<f32>,
}

/// The shape of the collision detection for [Collider]
#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Component, Reflect)]
#[reflect(Component, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColliderShape {
    Sphere(Sphere),
    Capsule(Capsule),
}

impl Default for ColliderShape {
    fn default() -> Self {
        Self::Sphere(Sphere::default())
    }
}

impl ColliderShape {
    /// Returns the collision vector from the collider to the target position.
    pub fn apply_collision(
        &self,
        next_tail: &mut Vec3,
        collider: &GlobalTransform,
        head_global_pos: Vec3,
        joint_radius: f32,
        bone_length: f32,
    ) {
        let (scale, _, _) = collider.to_scale_rotation_translation();
        let max_collider_scale = scale.abs().max_element();
        match self {
            Self::Sphere(sphere) => {
                let translation = collider.transform_point(Vec3::from(sphere.offset));
                let radius = joint_radius + sphere.radius * max_collider_scale;
                apply_radial_collision(
                    next_tail,
                    translation,
                    radius,
                    head_global_pos,
                    bone_length,
                );
            }
            Self::Capsule(capsule) => {
                let start = collider.transform_point(Vec3::from(capsule.offset));
                let end = collider.transform_point(Vec3::from(capsule.tail));
                let axis = end - start;
                let axis_length_squared = axis.length_squared();
                let closest_point = if axis_length_squared > f32::EPSILON {
                    let along_axis =
                        ((*next_tail - start).dot(axis) / axis_length_squared).clamp(0.0, 1.0);
                    start + axis * along_axis
                } else {
                    start
                };
                let radius = joint_radius + capsule.radius * max_collider_scale;
                apply_radial_collision(
                    next_tail,
                    closest_point,
                    radius,
                    head_global_pos,
                    bone_length,
                );
            }
        }
    }

    #[inline]
    pub const fn radius(&self) -> f32 {
        match self {
            Self::Sphere(sphere) => sphere.radius,
            Self::Capsule(capsule) => capsule.radius,
        }
    }
}

fn apply_radial_collision(
    next_tail: &mut Vec3,
    collider_center: Vec3,
    radius: f32,
    head_global_pos: Vec3,
    bone_length: f32,
) {
    if !radius.is_finite() || radius < 0.0 || !bone_length.is_finite() || bone_length < 0.0 {
        return;
    }
    let delta = *next_tail - collider_center;
    let distance = delta.length();
    let penetration = radius - distance;
    if penetration <= 0.0 || !penetration.is_finite() {
        return;
    }

    // A degenerate collider-center sample still needs a deterministic push
    // direction. This also avoids normalizing a zero vector for a zero-length
    // capsule or a tail exactly on its centerline.
    let direction = delta.try_normalize().unwrap_or(Vec3::Y);
    let surface_point = *next_tail + direction * penetration;
    let from_head = surface_point - head_global_pos;
    let constrained_direction = from_head.try_normalize().unwrap_or(direction);
    *next_tail = head_global_pos + constrained_direction * bone_length;
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Component, Reflect, Default)]
#[reflect(Component, Serialize, Deserialize)]
pub struct Sphere {
    /// Local coordinate of the sphere center
    pub offset: [f32; 3],
    /// Radius of the sphere
    pub radius: f32,
}

/// 楕円形の
#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, Component, Reflect, Default)]
#[reflect(Component, Serialize, Deserialize)]
pub struct Capsule {
    /// Local coordinate of the center of the half sphere at the start point of the capsule
    pub offset: [f32; 3],
    /// Radius of the half sphere and cylinder part of the capsule
    pub radius: f32,
    /// Local coordinate of the center of the half sphere at the end point of the capsule
    pub tail: [f32; 3],
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::success;
    use crate::tests::TestResult;

    #[test]
    fn deserialize_vrmc_spring_bone() -> TestResult {
        let _spring_bone: VRMCSpringBone =
            serde_json::from_str(include_str!("vrmc_spring_bone.json"))?;
        success!()
    }

    #[test]
    fn deserialize_vrmc_spring_bone_without_optional_collections() -> TestResult {
        let spring_bone: VRMCSpringBone = serde_json::from_str(r#"{"specVersion":"1.0"}"#)?;

        assert!(spring_bone.colliders.is_empty());
        assert!(spring_bone.collider_groups.is_empty());
        assert!(spring_bone.springs.is_empty());
        success!()
    }

    #[test]
    fn reject_invalid_vrmc_spring_bone_collections() {
        for invalid in [
            "{}",
            r#"{"specVersion":"1.0","colliders":null}"#,
            r#"{"specVersion":"1.0","colliderGroups":null}"#,
            r#"{"specVersion":"1.0","springs":null}"#,
        ] {
            assert!(serde_json::from_str::<VRMCSpringBone>(invalid).is_err());
        }
    }

    #[test]
    fn spring_colliders_ignore_out_of_range_group_and_collider_indices() {
        let spring_bone = VRMCSpringBone {
            spec_version: "1.0".to_string(),
            colliders: vec![Collider {
                node: 0,
                shape: ColliderShape::default(),
            }],
            collider_groups: vec![ColliderGroup {
                name: Some("valid-group".to_string()),
                colliders: vec![0, u64::MAX],
            }],
            springs: vec![],
        };

        let colliders = spring_bone.spring_colliders(&[0, usize::MAX]);
        assert_eq!(colliders.len(), 1);
        assert_eq!(colliders[0].node, 0);
    }

    #[test]
    fn capsule_collider_pushes_spring_tail_and_keeps_bone_length() {
        use bevy::prelude::{GlobalTransform, Vec3};

        let collider = ColliderShape::Capsule(Capsule {
            offset: [0.0, -1.0, 0.0],
            radius: 0.5,
            tail: [0.0, 1.0, 0.0],
        });
        let head = Vec3::new(0.2, -1.0, 0.0);
        let mut next_tail = Vec3::new(0.2, 0.0, 0.0);
        let before = next_tail;

        collider.apply_collision(&mut next_tail, &GlobalTransform::IDENTITY, head, 0.1, 1.0);

        assert_ne!(next_tail, before);
        let expected = head + Vec3::new(0.4, 1.0, 0.0).normalize();
        assert!(next_tail.abs_diff_eq(expected, 1.0e-5));
        assert!((next_tail.distance(head) - 1.0).abs() < 1.0e-5);
    }

    #[test]
    fn capsule_collider_leaves_a_clear_tail_unchanged() {
        use bevy::prelude::{GlobalTransform, Vec3};

        let collider = ColliderShape::Capsule(Capsule {
            offset: [0.0, -1.0, 0.0],
            radius: 0.5,
            tail: [0.0, 1.0, 0.0],
        });
        let mut next_tail = Vec3::new(2.0, 0.0, 0.0);
        let before = next_tail;
        collider.apply_collision(
            &mut next_tail,
            &GlobalTransform::IDENTITY,
            Vec3::new(2.0, -1.0, 0.0),
            0.1,
            1.0,
        );

        assert_eq!(next_tail, before);
    }

    #[test]
    fn zero_length_capsule_behaves_like_a_sphere() {
        use bevy::prelude::{GlobalTransform, Vec3};

        let collider = ColliderShape::Capsule(Capsule {
            offset: [0.0; 3],
            radius: 0.5,
            tail: [0.0; 3],
        });
        let mut next_tail = Vec3::ZERO;
        collider.apply_collision(
            &mut next_tail,
            &GlobalTransform::IDENTITY,
            Vec3::new(0.0, -1.0, 0.0),
            0.1,
            2.0,
        );

        assert_eq!(next_tail, Vec3::new(0.0, 1.0, 0.0));
    }
}

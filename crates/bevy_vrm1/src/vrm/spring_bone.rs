pub(crate) mod initialize;
pub mod registry;
mod update;
pub use update::SpringUpdateCount;

use crate::prelude::ColliderShape;
use crate::vrm::spring_bone::initialize::SpringBoneInitializePlugin;
use crate::vrm::spring_bone::registry::SpringBoneRegistryPlugin;
use crate::vrm::spring_bone::update::SpringBoneUpdatePlugin;
use bevy::app::App;
use bevy::math::{Mat4, Quat, Vec3};
use bevy::prelude::*;

/// The component that holds the spring bone state of each Joint
///
/// Implement the method described in the  [Official documentation](https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_springBone-1.0/README.ja.md#%E5%88%9D%E6%9C%9F%E5%8C%96)
#[derive(PartialEq, Debug, Clone, Default, Reflect, Component)]
#[reflect(Default, Component)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub(crate) struct SpringJointState {
    prev_tail: Vec3,
    current_tail: Vec3,
    bone_axis: Vec3,
    bone_length: f32,
    initial_local_matrix: Mat4,
    initial_local_rotation: Quat,
}

impl SpringJointState {
    /// Resets the velocity by setting `prev_tail` to `current_tail`.
    ///
    /// This eliminates the inertia term `(current_tail - prev_tail)` in
    /// the Verlet integration, preventing spring bones from bouncing
    /// after sudden bone movements (e.g. animation transitions).
    pub(crate) fn reset_velocity(&mut self) {
        self.prev_tail = self.current_tail;
    }
}

#[derive(Component, Debug, Clone, PartialEq, Default, Reflect)]
#[reflect(Component, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct SpringRoot {
    /// Represents a list of entity of spring joints belonging to the spring chain.
    /// This component is inserted into the root entity of the chain.
    pub joints: SpringJoints,

    pub colliders: SpringColliders,

    /// If the spring chain has a center node,
    /// The inertia of the spring bone is evaluated in the [`Center Space`](https://github.com/vrm-c/vrm-specification/tree/master/specification/VRMC_springBone-1.0#center-space).
    pub center_node: SpringCenterNode,
}

#[derive(Eq, PartialEq, Debug, Clone, Default, Deref, Reflect)]
#[reflect(Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct SpringJoints(pub Vec<Entity>);

#[derive(PartialEq, Debug, Clone, Default, Deref, Reflect)]
#[reflect(Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct SpringColliders(pub Vec<(Entity, ColliderShape)>);

#[derive(Eq, PartialEq, Debug, Clone, Default, Deref, Reflect)]
#[reflect(Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct SpringCenterNode(pub Option<Entity>);

#[derive(Component, Debug, Copy, Clone, Default, PartialEq, Reflect)]
#[reflect(Default, Component)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", reflect(Serialize, Deserialize))]
pub struct SpringJointProps {
    pub drag_force: f32,
    pub gravity_dir: Vec3,
    pub gravity_power: f32,
    pub hit_radius: f32,
    pub stiffness: f32,
}
/// Clear residual spring velocity for just one avatar without changing its rig.
#[derive(EntityEvent, Debug)]
pub struct ResetSpringVelocity {
    pub entity: Entity,
}

fn on_reset_spring_velocity(
    reset: On<ResetSpringVelocity>,
    roots: Query<&SpringRoot>,
    mut states: Query<&mut SpringJointState>,
    children: Query<&Children>,
) {
    reset_spring_bone_velocities(reset.event_target(), &roots, &mut states, &children);
}

pub(crate) fn reset_spring_bone_velocities(
    entity: Entity,
    roots: &Query<&SpringRoot>,
    states: &mut Query<&mut SpringJointState>,
    children: &Query<&Children>,
) {
    let mut pending = vec![entity];
    while let Some(entity) = pending.pop() {
        if let Ok(root) = roots.get(entity) {
            for &joint in root.joints.iter() {
                if let Ok(mut state) = states.get_mut(joint) {
                    state.reset_velocity();
                }
            }
        }
        if let Ok(next) = children.get(entity) {
            pending.extend(next.into_iter().copied());
        }
    }
}

pub struct VrmSpringBonePlugin;

impl Plugin for VrmSpringBonePlugin {
    fn build(
        &self,
        app: &mut App,
    ) {
        app.register_type::<SpringRoot>()
            .register_type::<SpringJointState>()
            .register_type::<SpringJoints>()
            .register_type::<SpringColliders>()
            .register_type::<SpringCenterNode>()
            .register_type::<SpringJointProps>()
            .add_observer(on_reset_spring_velocity)
            .add_plugins((
                SpringBoneInitializePlugin,
                SpringBoneRegistryPlugin,
                SpringBoneUpdatePlugin,
            ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_affects_only_springs_under_the_target_avatar() {
        let mut app = App::new();
        app.add_observer(on_reset_spring_velocity);
        let world = app.world_mut();
        let initial = SpringJointState { prev_tail: Vec3::ZERO, current_tail: Vec3::Y, ..default() };
        let mut make_avatar = || {
            let model = world.spawn_empty().id();
            let joint = world.spawn(initial.clone()).id();
            let spring = world.spawn(SpringRoot { joints: SpringJoints(vec![joint]), ..default() }).id();
            world.entity_mut(model).add_child(spring);
            (model, joint)
        };
        let (first, first_joint) = make_avatar();
        let (_, second_joint) = make_avatar();
        world.trigger(ResetSpringVelocity { entity: first });
        assert_eq!(world.get::<SpringJointState>(first_joint).unwrap().prev_tail, Vec3::Y);
        assert_eq!(world.get::<SpringJointState>(second_joint).unwrap().prev_tail, Vec3::ZERO);
    }
}

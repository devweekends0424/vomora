use crate::prelude::ChildSearcher;
use crate::vrm::spring_bone::{SpringJointState, SpringRoot};
use crate::vrma::VrmAnimationNodeIndex;
use bevy::animation::{AnimationPlayer, RepeatAnimation};
use bevy::app::{App, Plugin};
use bevy::prelude::*;
use std::time::Duration;

/// The trigger event to play the Vrma's animation.
///
/// You need to emit this via [`On`] with the target entity of the VRMA you want to play the animation on.
///
/// If there are multiple VRMA entities, the animation of all other VRMAs will be stopped except for the one specified in the trigger.
#[derive(EntityEvent, Debug, Reflect)]
pub struct PlayVrma {
    #[event_target]
    pub vrma: Entity,

    /// Repetition behavior of an animation.
    pub repeat: RepeatAnimation,

    /// A time until the existing animation fades out.
    pub transition_duration: Duration,

    /// If true, resets all `SpringBone` velocities on the parent VRM entity
    /// to prevent bouncing caused by sudden bone movements during animation transitions.
    pub reset_spring_bones: bool,
}

impl PlayVrma {
    /// Creates a new `PlayVrma` event with default settings.
    ///
    /// Default repeat is [`RepeatAnimation::Never`] and transition duration is 300 milliseconds.
    pub fn new(entity: Entity) -> Self {
        Self {
            vrma: entity,
            repeat: RepeatAnimation::Never,
            transition_duration: Duration::from_millis(300),
            reset_spring_bones: false,
        }
    }
}

/// The trigger event to stop the Vrma's animation.
///You need to emit this via [`On`] with the target entity of the VRMA you want to stop the animation on.
#[derive(EntityEvent, Debug)]
pub struct StopVrma {
    pub entity: Entity,
}

/// Players that actually accepted this VRMA node. An empty list means no player was ready.
#[derive(Component, Debug)]
pub struct VrmaPlayback {
    pub vrm: Entity,
    pub node: AnimationNodeIndex,
    pub players: Vec<Entity>,
}

impl VrmaPlayback {
    /// Rebuild only after retiring source entities and checking their transitions have ended.
    pub fn refresh_graph(commands: &mut Commands, vrm: Entity) {
        commands.trigger(super::animation_graph::RequestUpdateAnimationGraph { vrm });
    }
}

pub(super) struct VrmaAnimationPlayPlugin;

impl Plugin for VrmaAnimationPlayPlugin {
    fn build(
        &self,
        app: &mut App,
    ) {
        app.register_type::<PlayVrma>()
            .add_observer(apply_play_vrma)
            .add_observer(apply_stop_vrma);
    }
}

fn apply_play_vrma(
    trigger: On<PlayVrma>,
    mut commands: Commands,
    mut players: Query<(
        &mut Transform,
        &mut AnimationPlayer,
        Option<&mut AnimationTransitions>,
    )>,
    searcher: ChildSearcher,
    parents: Query<&ChildOf>,
    childrens: Query<&Children>,
    vrmas: Query<&VrmAnimationNodeIndex>,
    spring_roots: Query<&SpringRoot>,
    mut joint_states: Query<&mut SpringJointState>,
) {
    let vrma_entity = trigger.event_target();
    let Ok(ChildOf(vrm_entity)) = parents.get(vrma_entity) else {
        return;
    };
    let Ok(node_index) = vrmas.get(vrma_entity) else {
        return;
    };
    let mut targets = Vec::new();
    if let Some(root) = searcher.find_root_bone(*vrm_entity)
        && let Ok((_, mut player, Some(mut transitions))) = players.get_mut(root)
    {
        transitions
            .play(&mut player, node_index.0, trigger.transition_duration)
            .set_repeat(trigger.repeat);
        targets.push(root);
    }
    if let Some(expressions_root) = searcher.find_expressions_root(*vrm_entity)
        && let Ok(children) = childrens.get(expressions_root)
    {
        for child in children.iter() {
            if let Ok((mut tf, mut player, _)) = players.get_mut(child) {
                tf.translation.x = 0.0;
                player.stop_all();
                player.play(node_index.0).set_repeat(trigger.repeat);
                targets.push(child);
            }
        }
    }
    if trigger.reset_spring_bones && !targets.is_empty() {
        reset_spring_bone_velocities(*vrm_entity, &spring_roots, &mut joint_states, &childrens);
    }
    commands.entity(vrma_entity).insert(VrmaPlayback {
        vrm: *vrm_entity,
        node: node_index.0,
        players: targets,
    });
}

/// Recursively traverses descendants of `entity` to find all [`SpringRoot`] components
/// and resets the velocity of their [`SpringJointState`]s.
fn reset_spring_bone_velocities(
    entity: Entity,
    spring_roots: &Query<&SpringRoot>,
    joint_states: &mut Query<&mut SpringJointState>,
    children: &Query<&Children>,
) {
    let Ok(entity_children) = children.get(entity) else {
        return;
    };
    for child in entity_children.into_iter().copied() {
        if let Ok(root) = spring_roots.get(child) {
            for &joint in root.joints.iter() {
                if let Ok(mut state) = joint_states.get_mut(joint) {
                    state.reset_velocity();
                }
            }
        }
        reset_spring_bone_velocities(child, spring_roots, joint_states, children);
    }
}

fn apply_stop_vrma(
    trigger: On<StopVrma>,
    bindings: Query<&VrmaPlayback>,
    mut players: Query<(&mut AnimationPlayer, Option<&mut Transform>, Has<AnimationTransitions>)>,
) {
    let Ok(binding) = bindings.get(trigger.event_target()) else {
        return;
    };
    for &entity in &binding.players {
        if let Ok((mut player, transform, has_transitions)) = players.get_mut(entity)
            && player.is_playing_animation(binding.node)
        {
            player.stop(binding.node);
            if !has_transitions && let Some(mut weight) = transform {
                weight.translation.x = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::prelude::*;
    use crate::tests::test_app;
    use crate::vrma::VrmAnimationNodeIndex;
    use crate::vrma::animation::play::VrmaAnimationPlayPlugin;
    use bevy::ecs::system::RunSystemOnce;
    use bevy::prelude::*;

    #[test]
    fn test_play_vrma() {
        let mut app = test_app();
        app.add_plugins(VrmaAnimationPlayPlugin);

        let vrm = app.world_mut().spawn_empty().id();
        let vrma = app.world_mut().spawn(VrmAnimationNodeIndex::default()).id();
        app.world_mut().commands().entity(vrm).add_child(vrma);

        app.world_mut().commands().entity(vrm).with_child((
            Name::new(Vrm::ROOT_BONE),
            Transform::default(),
            AnimationPlayer::default(),
            AnimationTransitions::default(),
        ));

        app.world_mut()
            .commands()
            .entity(vrma)
            .trigger(PlayVrma::new);
        app.update();

        app.world_mut()
            .run_system_once(|player: Query<&AnimationPlayer>| {
                let player = player.single().expect("Failed to find AnimationPlayer");
                assert!(!player.all_finished());
            })
            .unwrap();
    }

    #[test]
    fn test_stop_vrma() {
        let mut app = App::new();
        app.add_plugins(VrmaAnimationPlayPlugin);
        let vrm = app.world_mut().spawn_empty().id();
        let vrma = app.world_mut().spawn((VrmAnimationNodeIndex::default(), ChildOf(vrm))).id();
        let root = app.world_mut().spawn((
            ChildOf(vrm),
            Name::new(Vrm::ROOT_BONE),
            Transform::default(),
            AnimationPlayer::default(),
            AnimationTransitions::default(),
        )).id();
        let expressions = app.world_mut().spawn((ChildOf(vrm), Name::new(Vrm::EXPRESSIONS_ROOT))).id();
        let expression = app.world_mut().spawn((
            ChildOf(expressions), Transform::default(), AnimationPlayer::default(),
        )).id();
        let unrelated = app.world_mut().spawn((ChildOf(vrm), AnimationPlayer::default())).id();
        let node = app.world().get::<VrmAnimationNodeIndex>(vrma).unwrap().0;
        app.world_mut().get_mut::<AnimationPlayer>(unrelated).unwrap().play(node);
        app.world_mut().trigger(PlayVrma::new(vrma));
        app.update();
        assert_eq!(app.world().get::<VrmaPlayback>(vrma).unwrap().players, [root, expression]);
        for entity in [root, expression] {
            assert!(app.world().get::<AnimationPlayer>(entity).unwrap().is_playing_animation(node));
        }
        app.world_mut().trigger(StopVrma { entity: vrma });
        app.update();
        for entity in [root, expression] {
            assert!(!app.world().get::<AnimationPlayer>(entity).unwrap().is_playing_animation(node));
        }
        assert!(app.world().get::<AnimationPlayer>(unrelated).unwrap().is_playing_animation(node));
    }

    #[test]
    fn missing_player_does_not_acknowledge_playback() {
        let mut app = App::new();
        app.add_plugins(VrmaAnimationPlayPlugin);
        let vrm = app.world_mut().spawn_empty().id();
        let vrma = app.world_mut().spawn((VrmAnimationNodeIndex::default(), ChildOf(vrm))).id();
        app.world_mut().trigger(PlayVrma::new(vrma));
        app.update();
        assert!(app.world().get::<VrmaPlayback>(vrma).unwrap().players.is_empty());
    }
}

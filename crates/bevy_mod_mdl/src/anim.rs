use bevy_asset::{Assets, Handle};
use bevy_ecs::{
    component::Component,
    query::Has,
    reflect::{ReflectComponent, ReflectResource},
    resource::Resource,
    system::{Query, Res},
};
use bevy_open_vat::{asset::VatAnimationClip, data::VatAnimator};
use bevy_reflect::Reflect;
use bevy_time::Time;

use crate::{CalculatedMdlSettings, Mdl, vat::FrameRows};

/// How MDL animations move from pose to pose.
///
/// With interpolation enabled, models fade between poses on the GPU instead of snapping, like
/// `r_lerpmodels` in QuakeSpasm and FitzQuake.
#[derive(Resource, Reflect, Clone, Copy, Debug, PartialEq)]
#[reflect(Resource)]
pub struct MdlInterpolation {
    /// Whether to fade between poses. Models with [`MdlNoLerp`] always snap.
    pub enabled: bool,
    /// How long, in seconds, the fade to a newly selected frame takes. Poses within a frame
    /// group fade over the time each pose is shown instead.
    pub frame_secs: f32,
}

impl Default for MdlInterpolation {
    fn default() -> Self {
        // Quake's fixed lerp time, used by QuakeSpasm when the server doesn't send one.
        Self { enabled: false, frame_secs: 0.1 }
    }
}

/// Opts a model out of [`MdlInterpolation`], so that it always snaps from pose to pose.
#[derive(Component, Reflect, Default, Clone, Copy, Debug)]
#[reflect(Component)]
pub struct MdlNoLerp;

/// A single pose of an MDL frame.
#[derive(Reflect, Clone, Debug)]
pub struct MdlPose {
    /// How long the pose is shown before the next pose of a frame group.
    pub duration_secs: f64,
    /// A clip showing only this pose.
    pub clip: Handle<VatAnimationClip>,
}

/// The poses of an MDL frame (a single pose, or a group of poses that animate on their own).
#[derive(Reflect, Clone, Debug)]
pub struct MdlFrameAnim {
    /// Where the frame's poses are stored in the VAT texture.
    pub rows: FrameRows,
    pub poses: Vec<MdlPose>,
}

/// Steps through the poses of the current MDL frame, snapping or fading from pose to pose
/// depending on [`MdlInterpolation`].
///
/// The poses themselves are shown on the GPU by the entity's [`VatAnimator`].
// TODO: Link this up with `AnimationPlayer`?
#[derive(Debug, Component, Reflect, Clone, Default)]
#[reflect(Component)]
pub struct MdlAnimPlayer {
    /// The current MDL frame.
    frame: usize,
    /// The current pose within the frame.
    pose: usize,
    next_pose_time: f64,
    /// Whether the frame was selected since the last pose was shown.
    dirty: bool,
    /// Whether a pose has been shown yet. The first pose always snaps, rather than fading in
    /// from whatever the animator was created with.
    shown: bool,
}

impl MdlAnimPlayer {
    pub fn new(frame: usize) -> Self {
        Self { frame, pose: 0, next_pose_time: f64::NEG_INFINITY, dirty: true, shown: false }
    }

    /// The current MDL frame.
    pub fn frame(&self) -> usize {
        self.frame
    }

    /// Switches to `frame`, starting from its first pose.
    ///
    /// This is the single place where frame-to-frame transitions happen: with
    /// [`MdlInterpolation`] the model fades to the new frame over
    /// [`frame_secs`](MdlInterpolation::frame_secs), otherwise it snaps.
    pub fn select_frame(&mut self, frame: usize) {
        self.frame = frame;
        self.pose = 0;
        self.dirty = true;
    }
}

/// How to move to a newly selected pose.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Transition {
    Snap,
    /// Crossfade over this many seconds.
    Fade(f32),
}

/// `frame_changed` is whether the pose was reached by selecting a frame rather than by stepping
/// through a frame group, and `pose_secs` is how long the new pose will be shown.
fn transition(
    lerp: bool,
    shown: bool,
    frame_changed: bool,
    interp: &MdlInterpolation,
    pose_secs: f64,
) -> Transition {
    if !lerp || !shown {
        Transition::Snap
    } else if frame_changed {
        Transition::Fade(interp.frame_secs)
    } else {
        Transition::Fade(pose_secs as f32)
    }
}

/// Shows `clip` immediately, dropping any fade in progress.
fn snap(animator: &mut VatAnimator, clip: Handle<VatAnimationClip>, time: &Time) {
    animator.clear_blend();
    animator.play(clip, time);
}

pub(crate) fn animate_mdl_poses(
    mut entities: Query<(
        &CalculatedMdlSettings,
        &mut MdlAnimPlayer,
        &mut VatAnimator,
        Has<MdlNoLerp>,
    )>,
    mdls: Res<Assets<Mdl>>,
    interp: Res<MdlInterpolation>,
    time: Res<Time>,
) {
    let now = time.elapsed_secs_f64();

    for (settings, mut player, mut animator, no_lerp) in &mut entities {
        let lerp = interp.enabled && !no_lerp;
        if animator.blending() != lerp {
            animator.set_blending(lerp);
            if !lerp && let Some(target) = animator.blend_clip().cloned() {
                // Finish a fade in progress, rather than leaving the model on the pose it was
                // fading away from.
                snap(&mut animator, target, &time);
            }
        }

        if !player.dirty && now < player.next_pose_time {
            continue;
        }

        let Some(frame) = mdls.get(&settings.mdl).and_then(|mdl| mdl.frame_anims.get(player.frame))
        else {
            continue;
        };

        let (last_pose_time, new_pose) = if player.dirty {
            (now, player.pose)
        } else {
            (player.next_pose_time, player.pose + 1)
        };

        let new_pose = new_pose % frame.poses.len();
        let pose = &frame.poses[new_pose];

        if player.dirty || new_pose != player.pose {
            match transition(lerp, player.shown, player.dirty, &interp, pose.duration_secs) {
                Transition::Snap => snap(&mut animator, pose.clip.clone(), &time),
                Transition::Fade(secs) => animator.crossfade_to(pose.clip.clone(), 0., secs, &time),
            }
        }

        player.pose = new_pose;
        player.next_pose_time = last_pose_time + pose.duration_secs;
        player.dirty = false;
        player.shown = true;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy_ecs::{entity::Entity, system::RunSystemOnce as _, world::World};
    use bevy_transform::components::Transform;

    use super::*;

    const ON: MdlInterpolation = MdlInterpolation { enabled: true, frame_secs: 0.1 };

    #[test]
    fn transitions() {
        // The first pose snaps, whatever the settings.
        assert_eq!(transition(true, false, true, &ON, 0.3), Transition::Snap);
        // Disabled (or opted out) snaps.
        assert_eq!(transition(false, true, true, &ON, 0.3), Transition::Snap);
        assert_eq!(transition(false, true, false, &ON, 0.3), Transition::Snap);
        // A new frame fades over `frame_secs`, a group's next pose over its own duration.
        assert_eq!(transition(true, true, true, &ON, 0.3), Transition::Fade(0.1));
        assert_eq!(transition(true, true, false, &ON, 0.3), Transition::Fade(0.3));
    }

    struct Fixture {
        world: World,
        entity: Entity,
        /// Frame 0 and 1 are single poses, frame 2 is a group of two 0.2 s poses.
        clips: [Handle<VatAnimationClip>; 4],
    }

    impl Fixture {
        fn new() -> Self {
            let mut world = World::new();
            world.insert_resource(Time::<()>::default());
            world.insert_resource(ON);

            let mut clip_assets = Assets::<VatAnimationClip>::default();
            let clips = [1, 2, 3, 4].map(|row| clip_assets.add(crate::vat::pose_clip(row)));
            let pose = |clip: usize, duration_secs| MdlPose {
                duration_secs,
                clip: clips[clip].clone(),
            };
            let frame = |poses| MdlFrameAnim { rows: FrameRows { start: 0, end: 1 }, poses };

            let mut mdls = Assets::<Mdl>::default();
            let mdl = mdls.add(Mdl {
                radius: 0.,
                frames: vec![],
                transform: Transform::default(),
                lightmap: Handle::default(),
                textures: vec![],
                materials: vec![],
                frame_anims: vec![
                    frame(vec![pose(0, f64::INFINITY)]),
                    frame(vec![pose(1, f64::INFINITY)]),
                    frame(vec![pose(2, 0.2), pose(3, 0.2)]),
                ],
                flags: Default::default(),
                mesh: Handle::default(),
                vat_texture: Handle::default(),
                remap: Handle::default(),
            });
            world.insert_resource(mdls);
            world.insert_resource(clip_assets);

            let entity = world
                .spawn((
                    CalculatedMdlSettings { frame: 0, skin: 0, mdl, cur_animation: 0, cur_skin: 0 },
                    MdlAnimPlayer::new(0),
                    VatAnimator::new(Handle::default(), Handle::default(), clips[0].clone()),
                ))
                .id();

            let mut fixture = Self { world, entity, clips };
            fixture.run();
            fixture
        }

        fn run(&mut self) {
            self.world.run_system_once(animate_mdl_poses).unwrap();
        }

        fn advance(&mut self, secs: f32) {
            self.world.resource_mut::<Time>().advance_by(Duration::from_secs_f32(secs));
        }

        fn select_frame(&mut self, frame: usize) {
            self.world.get_mut::<MdlAnimPlayer>(self.entity).unwrap().select_frame(frame);
        }

        fn animator(&self) -> &VatAnimator {
            self.world.get::<VatAnimator>(self.entity).unwrap()
        }

        fn blend_weight(&self) -> f32 {
            self.animator().blend_weight(self.world.resource::<Time>())
        }
    }

    #[test]
    fn first_pose_snaps() {
        let f = Fixture::new();
        assert!(f.animator().blending());
        assert_eq!(f.animator().current_clip(), &f.clips[0]);
        assert_eq!(f.animator().blend_clip(), None);
    }

    #[test]
    fn frame_change_fades() {
        let mut f = Fixture::new();
        f.advance(1.);
        f.select_frame(1);
        f.run();
        assert_eq!(f.animator().current_clip(), &f.clips[0]);
        assert_eq!(f.animator().blend_clip(), Some(&f.clips[1]));
        assert_eq!(f.blend_weight(), 0.);

        f.advance(0.05);
        assert!((f.blend_weight() - 0.5).abs() < 1e-3, "{}", f.blend_weight());
        f.advance(0.05);
        assert!((f.blend_weight() - 1.).abs() < 1e-3, "{}", f.blend_weight());
    }

    #[test]
    fn group_poses_fade_over_their_duration() {
        let mut f = Fixture::new();
        f.advance(1.);
        f.select_frame(2);
        f.run();
        assert_eq!(f.animator().blend_clip(), Some(&f.clips[2]));

        // The next pose starts fading in once the first has been shown for its duration,
        // which has finished the fade to the first.
        f.advance(0.2);
        f.run();
        assert_eq!(f.animator().current_clip(), &f.clips[2]);
        assert_eq!(f.animator().blend_clip(), Some(&f.clips[3]));
        f.advance(0.1);
        assert!((f.blend_weight() - 0.5).abs() < 1e-3, "{}", f.blend_weight());
    }

    #[test]
    fn disabling_finishes_the_fade() {
        let mut f = Fixture::new();
        f.advance(1.);
        f.select_frame(1);
        f.run();
        f.advance(0.05);

        f.world.resource_mut::<MdlInterpolation>().enabled = false;
        f.run();
        assert!(!f.animator().blending());
        assert_eq!(f.animator().current_clip(), &f.clips[1]);
        assert_eq!(f.animator().blend_clip(), None);

        f.select_frame(0);
        f.run();
        assert_eq!(f.animator().current_clip(), &f.clips[0]);
        assert_eq!(f.animator().blend_clip(), None);
    }

    #[test]
    fn no_lerp_snaps() {
        let mut f = Fixture::new();
        f.world.entity_mut(f.entity).insert(MdlNoLerp);
        f.run();
        assert!(!f.animator().blending());

        f.select_frame(1);
        f.run();
        assert_eq!(f.animator().current_clip(), &f.clips[1]);
        assert_eq!(f.animator().blend_clip(), None);
    }
}

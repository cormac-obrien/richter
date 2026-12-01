use bevy_asset::{Assets, Handle};
use bevy_ecs::{
    component::Component,
    reflect::ReflectComponent,
    system::{Query, Res},
};
use bevy_open_vat::{asset::VatAnimationClip, data::VatAnimator};
use bevy_reflect::Reflect;
use bevy_time::Time;

use crate::{CalculatedMdlSettings, Mdl, vat::FrameRows};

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

/// Steps through the poses of the current MDL frame, snapping from pose to pose.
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
    dirty: bool,
}

impl MdlAnimPlayer {
    pub fn new(frame: usize) -> Self {
        Self { frame, pose: 0, next_pose_time: f64::NEG_INFINITY, dirty: true }
    }

    /// The current MDL frame.
    pub fn frame(&self) -> usize {
        self.frame
    }

    /// Switches to `frame`, starting from its first pose.
    ///
    /// This is the single place where frame-to-frame transitions happen; models currently snap
    /// to the new frame.
    pub fn select_frame(&mut self, frame: usize) {
        self.frame = frame;
        self.pose = 0;
        self.dirty = true;
    }
}

pub(crate) fn animate_mdl_poses(
    mut entities: Query<(&CalculatedMdlSettings, &mut MdlAnimPlayer, &mut VatAnimator)>,
    mdls: Res<Assets<Mdl>>,
    time: Res<Time>,
) {
    let now = time.elapsed_secs_f64();

    for (settings, mut player, mut animator) in &mut entities {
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
            animator.play(pose.clip.clone(), &time);
        }

        player.pose = new_pose;
        player.next_pose_time = last_pose_time + pose.duration_secs;
        player.dirty = false;
    }
}

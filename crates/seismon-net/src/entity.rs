//! Entity state, baselines and delta updates.

use bevy_math::Vec3;
use bitflags::bitflags;

use super::*;

bitflags! {
    #[derive(Default, Copy, Clone, Ord, Debug, Eq, PartialOrd, PartialEq)]
    pub struct EntityEffects: u8 {
        const BRIGHT_FIELD = 0b0001;
        const MUZZLE_FLASH = 0b0010;
        const BRIGHT_LIGHT = 0b0100;
        const DIM_LIGHT    = 0b1000;
    }
}

/// The alpha of an entity that doesn't set one.
pub const DEFAULT_ALPHA: f32 = 1.0;
/// The scale of an entity that doesn't set one.
pub const DEFAULT_SCALE: f32 = 1.0;

#[derive(Clone, Debug, PartialEq)]
pub struct EntityState {
    pub origin: Vec3,
    pub angles: Vec3,
    pub model_id: u32,
    pub frame_id: u32,

    // TODO: more specific types for these
    pub colormap: u32,
    pub skin_id: u32,
    pub effects: EntityEffects,
    /// Opacity, from 0 (invisible) to 1 (opaque).
    pub alpha: f32,
    pub scale: f32,
}

impl Default for EntityState {
    fn default() -> Self {
        Self::uninitialized()
    }
}

impl EntityState {
    pub const fn uninitialized() -> EntityState {
        EntityState {
            origin: Vec3::ZERO,
            angles: Vec3::ZERO,
            model_id: 0,
            frame_id: 0,
            colormap: 0,
            skin_id: 0,
            effects: EntityEffects::empty(),
            alpha: DEFAULT_ALPHA,
            scale: DEFAULT_SCALE,
        }
    }

    pub fn spawn_baseline(&self, ent_id: u32) -> ServerCmd {
        ServerCmd::SpawnBaseline { ent_id, state: self.clone() }
    }

    pub fn make_update(&self, ent_id: u32, baseline: &Self) -> EntityUpdate {
        EntityUpdate {
            ent_id,
            model_id: Some(self.model_id).filter(|v| *v != baseline.model_id),
            frame_id: Some(self.frame_id).filter(|v| *v != baseline.frame_id),
            colormap: Some(self.colormap).filter(|v| *v != baseline.colormap),
            skin_id: Some(self.skin_id).filter(|v| *v != baseline.skin_id),
            effects: Some(self.effects).filter(|v| *v != baseline.effects),
            origin_x: Some(self.origin.x).filter(|v| *v != baseline.origin.x),
            pitch: Some(self.angles.x).filter(|v| *v != baseline.angles.x),
            origin_y: Some(self.origin.y).filter(|v| *v != baseline.origin.y),
            yaw: Some(self.angles.y).filter(|v| *v != baseline.angles.y),
            origin_z: Some(self.origin.z).filter(|v| *v != baseline.origin.z),
            roll: Some(self.angles.z).filter(|v| *v != baseline.angles.z),
            alpha: Some(self.alpha).filter(|v| *v != baseline.alpha),
            scale: Some(self.scale).filter(|v| *v != baseline.scale),
            // TODO: When should these be set?
            lerp_finish: None,
            no_lerp: false,
        }
    }

    /// The inverse of [`EntityState::make_update`]: treating `self` as the baseline, returns the
    /// full entity state described by `update`. Fields missing from the update take the baseline
    /// value (not the previously-received value), matching Quake's protocol.
    pub fn apply_update(&self, update: &EntityUpdate) -> EntityState {
        EntityState {
            origin: Vec3::new(
                update.origin_x.unwrap_or(self.origin.x),
                update.origin_y.unwrap_or(self.origin.y),
                update.origin_z.unwrap_or(self.origin.z),
            ),
            angles: Vec3::new(
                update.pitch.unwrap_or(self.angles.x),
                update.yaw.unwrap_or(self.angles.y),
                update.roll.unwrap_or(self.angles.z),
            ),
            model_id: update.model_id.unwrap_or(self.model_id),
            frame_id: update.frame_id.unwrap_or(self.frame_id),
            colormap: update.colormap.unwrap_or(self.colormap),
            skin_id: update.skin_id.unwrap_or(self.skin_id),
            effects: update.effects.unwrap_or(self.effects),
            alpha: update.alpha.unwrap_or(self.alpha),
            scale: update.scale.unwrap_or(self.scale),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntityUpdate {
    pub ent_id: u32,
    pub model_id: Option<u32>,
    pub frame_id: Option<u32>,
    pub colormap: Option<u32>,
    pub skin_id: Option<u32>,
    pub effects: Option<EntityEffects>,
    pub origin_x: Option<f32>,
    pub pitch: Option<f32>,
    pub origin_y: Option<f32>,
    pub yaw: Option<f32>,
    pub origin_z: Option<f32>,
    pub roll: Option<f32>,
    pub alpha: Option<f32>,
    pub scale: Option<f32>,
    /// How long, in seconds, until the entity finishes lerping to this state.
    pub lerp_finish: Option<f32>,
    pub no_lerp: bool,
}

impl EntityUpdate {
    pub const fn empty(ent_id: u32) -> Self {
        Self {
            ent_id,
            model_id: None,
            frame_id: None,
            colormap: None,
            skin_id: None,
            effects: None,
            origin_x: None,
            pitch: None,
            origin_y: None,
            yaw: None,
            origin_z: None,
            roll: None,
            alpha: None,
            scale: None,
            lerp_finish: None,
            no_lerp: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerData {
    pub on_ground: bool,
    pub in_water: bool,
    pub view_height: Option<f32>,
    pub ideal_pitch: Option<f32>,
    pub punch_pitch: Option<f32>,
    pub velocity_x: Option<f32>,
    pub punch_yaw: Option<f32>,
    pub velocity_y: Option<f32>,
    pub punch_roll: Option<f32>,
    pub velocity_z: Option<f32>,
    pub items: ItemFlags,
    pub weapon_frame: Option<u32>,
    pub armor: Option<u32>,
    pub weapon_model_id: Option<u32>,
    pub health: i32,
    pub ammo: u32,
    pub ammo_shells: u32,
    pub ammo_nails: u32,
    pub ammo_rockets: u32,
    pub ammo_cells: u32,
    pub active_weapon: u32,
    /// Opacity of the view model, from 0 (invisible) to 1 (opaque).
    pub weapon_alpha: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_entity_state_apply_update_inverts_make_update() {
        let baseline = EntityState {
            origin: Vec3::new(544.0, 288.0, 32.0),
            angles: Vec3::new(0.0, 90.0, 0.0),
            model_id: 1,
            colormap: 1,
            ..EntityState::uninitialized()
        };
        // Shares x, pitch, roll, model, colormap and skin with the baseline.
        let state = EntityState {
            origin: Vec3::new(544.0, 1536.0, 16.0),
            angles: Vec3::new(0.0, 180.0, 0.0),
            frame_id: 12,
            effects: EntityEffects::MUZZLE_FLASH,
            alpha: 0.5,
            ..baseline.clone()
        };

        let update = state.make_update(1, &baseline);
        assert_eq!(update.origin_x, None);
        assert_eq!(update.scale, None);
        assert_eq!(baseline.apply_update(&update), state);
    }

    #[test]
    fn test_entity_state_apply_empty_update_is_baseline() {
        let baseline = EntityState {
            origin: Vec3::new(544.0, 288.0, 32.0),
            angles: Vec3::new(10.0, 90.0, 5.0),
            model_id: 3,
            frame_id: 4,
            colormap: 2,
            skin_id: 1,
            effects: EntityEffects::DIM_LIGHT,
            alpha: 0.25,
            scale: 2.0,
        };

        assert_eq!(baseline.apply_update(&EntityUpdate::empty(7)), baseline);
    }
}

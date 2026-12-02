//! Protocol constants.

pub(crate) const HEADER_SIZE: usize = 8;

pub(crate) const FAST_UPDATE_FLAG: u8 = 0x80;

pub(crate) const VELOCITY_READ_FACTOR: f32 = 16.0;
pub(crate) const VELOCITY_WRITE_FACTOR: f32 = 1.0 / VELOCITY_READ_FACTOR;

pub(crate) const PARTICLE_DIRECTION_READ_FACTOR: f32 = 1.0 / 16.0;
pub(crate) const PARTICLE_DIRECTION_WRITE_FACTOR: f32 = 1.0 / PARTICLE_DIRECTION_READ_FACTOR;

pub(crate) const SOUND_ATTENUATION_WRITE_FACTOR: u8 = 64;
pub(crate) const SOUND_ATTENUATION_READ_FACTOR: f32 = 1.0 / SOUND_ATTENUATION_WRITE_FACTOR as f32;

/// The highest entity number that fits in a NetQuake sound message, which packs it into 13 bits.
pub(crate) const MAX_SOUND_ENTITY: u32 = (1 << 13) - 1;

pub static GAME_NAME: &str = "QUAKE";

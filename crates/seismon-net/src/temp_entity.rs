//! Temporary entities (explosions, beams, etc).

use bevy_math::Vec3;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PointEntityKind {
    Spike,
    SuperSpike,
    Gunshot,
    Explosion,
    ColorExplosion { color_start: u32, color_len: u32 },
    TarExplosion,
    WizSpike,
    KnightSpike,
    LavaSplash,
    Teleport,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BeamEntityKind {
    /// Lightning bolt
    Lightning {
        /// id of the lightning model to use. must be 1, 2, or 3.
        model_id: u32,
    },
    /// Grappling hook cable
    Grapple,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TempEntity {
    Point { kind: PointEntityKind, origin: Vec3 },
    Beam { kind: BeamEntityKind, entity_id: i32, start: Vec3, end: Vec3 },
}

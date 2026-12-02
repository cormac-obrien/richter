//! Bitflags used on the wire.

use bitflags::bitflags;

bitflags! {
    /// `U_*`
    #[derive(Copy, Clone, Ord, Debug, Eq, PartialOrd, PartialEq)]
    pub(crate) struct UpdateFlags: u32 {
        const MORE_BITS = 1 << 0;
        const ORIGIN_X = 1 << 1;
        const ORIGIN_Y = 1 << 2;
        const ORIGIN_Z = 1 << 3;
        const YAW = 1 << 4;
        const NO_LERP = 1 << 5;
        const FRAME = 1 << 6;
        const SIGNAL = 1 << 7;
        const PITCH = 1 << 8;
        const ROLL = 1 << 9;
        const MODEL = 1 << 10;
        const COLORMAP = 1 << 11;
        const SKIN = 1 << 12;
        const EFFECTS = 1 << 13;
        const LONG_ENTITY = 1 << 14;
        // FitzQuake
        const EXTEND1 = 1 << 15;
        const ALPHA = 1 << 16;
        const FRAME2 = 1 << 17;
        const MODEL2 = 1 << 18;
        const LERP_FINISH = 1 << 19;
        const SCALE = 1 << 20;
        const EXTEND2 = 1 << 23;
    }
}

bitflags! {
    /// `SU_*`
    #[derive(Copy, Clone, Ord, Debug, Eq, PartialOrd, PartialEq)]
    pub(crate) struct ClientUpdateFlags: u32 {
        const VIEW_HEIGHT = 1 << 0;
        const IDEAL_PITCH = 1 << 1;
        const PUNCH_PITCH = 1 << 2;
        const PUNCH_YAW = 1 << 3;
        const PUNCH_ROLL = 1 << 4;
        const VELOCITY_X = 1 << 5;
        const VELOCITY_Y = 1 << 6;
        const VELOCITY_Z = 1 << 7;
        const _AIM_ENT = 1 << 8; // unused
        const ITEMS = 1 << 9;
        const ON_GROUND = 1 << 10;
        const IN_WATER = 1 << 11;
        const WEAPON_FRAME = 1 << 12;
        const ARMOR = 1 << 13;
        const WEAPON = 1 << 14;
        // FitzQuake
        const EXTEND1 = 1 << 15;
        const WEAPON2 = 1 << 16;
        const ARMOR2 = 1 << 17;
        const AMMO2 = 1 << 18;
        const SHELLS2 = 1 << 19;
        const NAILS2 = 1 << 20;
        const ROCKETS2 = 1 << 21;
        const CELLS2 = 1 << 22;
        const EXTEND2 = 1 << 23;
        const WEAPON_FRAME2 = 1 << 24;
        const WEAPON_ALPHA = 1 << 25;
    }
}

bitflags! {
    /// `SND_*`
    #[derive(Copy, Clone, Ord, Debug, Eq, PartialOrd, PartialEq)]
    pub(crate) struct SoundFlags: u8 {
        const VOLUME = 1 << 0;
        const ATTENUATION = 1 << 1;
        const LOOPING = 1 << 2;
        // FitzQuake
        const LARGE_ENTITY = 1 << 3;
        const LARGE_SOUND = 1 << 4;
    }
}

bitflags! {
    /// `B_*`, for FitzQuake's `svc_spawnbaseline2` and `svc_spawnstatic2`.
    #[derive(Copy, Clone, Ord, Debug, Eq, PartialOrd, PartialEq)]
    pub(crate) struct BaselineFlags: u8 {
        const LARGE_MODEL = 1 << 0;
        const LARGE_FRAME = 1 << 1;
        const ALPHA = 1 << 2;
        const SCALE = 1 << 3;
    }
}

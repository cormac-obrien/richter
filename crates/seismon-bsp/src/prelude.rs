#[cfg(not(feature = "client"))]
pub(crate) use crate::util::{Aabb, Mesh3d};
pub(crate) use anyhow::anyhow;
#[cfg(feature = "client")]
pub(crate) use bevy::camera::primitives::Aabb;
#[cfg(all(feature = "client", feature = "bsp"))]
pub(crate) use bevy::light::IrradianceVolume;
pub(crate) use bevy::math::*;
pub(crate) use bevy::platform::collections::HashMap;
pub(crate) use bevy::prelude::*;
pub(crate) use bevy_mesh::Mesh;
pub(crate) use default_struct_builder::*;
pub(crate) use itertools::*;
#[cfg(feature = "bsp")]
pub(crate) use qbsp::prelude::*;
pub(crate) use serde::*;
pub(crate) use smart_default::SmartDefault;
pub(crate) use thiserror::Error;

pub use bevy_materialize::prelude::*;
#[cfg(feature = "bsp")]
pub use qbsp::{
    self, Palette, QUAKE_PALETTE,
    data::{BspTexFlags, LightmapStyle},
    mesh::lightmap::{ComputeLightmapSettings, LightmapAtlas},
};

#[cfg(all(feature = "client", feature = "bsp"))]
pub use crate::bsp::lighting::{LightingAnimator, LightingAnimators};
pub use crate::{
    BspLoaderAssetServer, BspLoaderPlugins,
    class::{
        QuakeClass, QuakeClassAppExt, ReflectQuakeClass,
        builtin::{KillTarget, Target, Targetable},
        scene_hooks::*,
    },
    config::BspLoaderConfig,
    qmap::QuakeMapEntity,
    util::IsSceneWorld,
};

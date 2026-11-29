//! Quake's sky: `bevy_trenchbroom`'s [`QuakeSkyMaterial`] drawn with our own shader, which projects
//! the two halves of the sky texture onto flat layers at different heights.

use bevy::{
    asset::{AssetPath, embedded_asset, embedded_path},
    prelude::*,
};
use bevy_trenchbroom::{config::TrenchBroomConfig, special_textures::QuakeSkyMaterial};

/// The size of a layer of a sky texture, in texels.
const TEXTURE_SIZE: f32 = 128.;
/// The size of a texel on a sky layer, in Quake units.
const TEXEL_SIZE: f32 = 60.;
/// How fast the sky drifts, in Quake units per second.
const SCROLL_SPEED: f32 = 320.;

pub(crate) struct SkyPlugin;

impl Plugin for SkyPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "sky.wesl");
    }
}

/// Makes BSPs loaded with `config` use our sky. Needs [`SkyPlugin`].
pub(crate) fn configure_sky(config: TrenchBroomConfig) -> TrenchBroomConfig {
    TrenchBroomConfig {
        embedded_quake_sky_shader: Some(
            AssetPath::from_path_buf(embedded_path!("sky.wesl")).with_source("embedded"),
        ),
        embedded_quake_sky_material: Some(sky_material),
        ..config
    }
}

fn sky_material() -> QuakeSkyMaterial {
    // In repeats of the texture per second.
    let scroll = Vec2::splat(SCROLL_SPEED / (TEXTURE_SIZE * TEXEL_SIZE));

    QuakeSkyMaterial { fg_scroll: scroll, bg_scroll: scroll, texture_scale: 1., ..default() }
}

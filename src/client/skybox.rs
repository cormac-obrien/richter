//! Skyboxes, as in FitzQuake: set by worldspawn's `sky` key, `svc_skybox` and the `sky` command.
//!
//! A skybox replaces the scrolling layers on the map's sky surfaces, which still hide whatever is
//! behind them, so it's drawn by our sky material (see `sky.wesl`) rather than as Bevy's `Skybox`.

use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    prelude::*,
    render::render_resource::{
        Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
    },
};
use bevy_mod_commands::{CvarCache, ExecResult, Registry, RegisterCmdExt as _};
use clap::Parser;
use seismon_bsp::{qmap::QuakeMapEntity, special_textures::QuakeSkyMaterial};
use serde::Deserialize;

use super::{ClientRoot, Connection};

/// The suffixes of a skybox's faces, in the order of Bevy's cubemap layers (+X, -X, +Y, -Y, +Z,
/// -Z, sampled as `sky.wesl` does).
///
/// With Bevy's axes mapped to Quake's as for the world, these are Quake's -Y, +Y, +Z, -Z, +X and
/// -X, which FitzQuake draws with `ft`, `bk`, `up`, `dn`, `rt` and `lf`. Each face is oriented
/// the same way in both, so none need rotating.
const FACE_SUFFIXES: [&str; 6] = ["ft", "bk", "up", "dn", "rt", "lf"];

/// The skybox of the current level, on the client's worldspawn. Like `Sky_NewMap`, each level
/// starts with the skybox from its worldspawn.
#[derive(Component, Default)]
pub struct MapSkybox {
    /// e.g. `"mysky"` for `gfx/env/mysky{rt,bk,lf,ft,up,dn}.tga`.
    name: Option<String>,
    /// The faces, while they load.
    faces: Option<[Handle<Image>; 6]>,
    cubemap: Option<Handle<Image>>,
}

impl MapSkybox {
    /// The skybox named by worldspawn's keys, which FitzQuake and QuakeSpasm read.
    pub fn worldspawn_name(worldspawn: &QuakeMapEntity) -> Option<String> {
        ["sky", "skyname", "qlsky"]
            .into_iter()
            .filter_map(|key| worldspawn.properties.get(key))
            .find(|name| !name.is_empty())
            .cloned()
    }

    pub fn new(name: Option<String>, asset_server: &AssetServer) -> Self {
        let mut skybox = Self::default();
        skybox.set(name, asset_server);
        skybox
    }

    fn set(&mut self, name: Option<String>, asset_server: &AssetServer) {
        let name = name.filter(|name| !name.is_empty());
        if name == self.name {
            return;
        }

        self.faces = name.as_ref().map(|name| {
            FACE_SUFFIXES.map(|suffix| asset_server.load(format!("gfx/env/{name}{suffix}.tga")))
        });
        self.cubemap = None;
        self.name = name;
    }
}

/// Changes the current level's skybox. `None` goes back to the map's own sky.
#[derive(Message, Clone, Debug, PartialEq)]
pub struct SetSkybox(pub Option<String>);

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct SkyVars {
    /// How much of the fog colour to blend into the sky, from 0 to 1.
    pub r_skyfog: f32,
}

pub(crate) struct SkyboxPlugin;

impl Plugin for SkyboxPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<SetSkybox>().add_systems(
            Update,
            (set_skybox, build_cubemaps, update_sky_materials).chain(),
        );
    }
}

fn set_skybox(
    mut messages: MessageReader<SetSkybox>,
    conn: Option<Res<Connection>>,
    mut skyboxes: Query<&mut MapSkybox>,
    asset_server: Res<AssetServer>,
) {
    let worldspawn = conn.as_ref().and_then(|conn| conn.client_state.as_ref()).map(|s| s.worldspawn);
    for SetSkybox(name) in messages.read() {
        if let Some(mut skybox) = worldspawn.and_then(|w| skyboxes.get_mut(w).ok()) {
            skybox.set(name.clone(), &asset_server);
        }
    }
}

/// Makes a cubemap of each skybox once its faces have loaded.
fn build_cubemaps(
    mut skyboxes: Query<&mut MapSkybox>,
    mut images: ResMut<Assets<Image>>,
    asset_server: Res<AssetServer>,
) {
    for mut skybox in &mut skyboxes {
        let Some(faces) = &skybox.faces else {
            continue;
        };
        let name = skybox.name.as_deref().unwrap_or_default();

        if let Some(failed) = faces.iter().find(|face| asset_server.load_state(*face).is_failed()) {
            let path = failed.path().map(|p| p.to_string()).unwrap_or_default();
            warn!("Couldn't load skybox {name}: couldn't load {path}");
            skybox.faces = None;
            continue;
        }

        let Some(faces) = faces.iter().map(|face| images.get(face)).collect::<Option<Vec<_>>>()
        else {
            continue;
        };

        let cubemap = match cubemap(&faces) {
            Ok(cubemap) => Some(images.add(cubemap)),
            Err(e) => {
                warn!("Couldn't load skybox {name}: {e}");
                None
            }
        };
        skybox.faces = None;
        skybox.cubemap = cubemap;
    }
}

/// Stacks six faces into a cubemap.
fn cubemap(faces: &[&Image]) -> Result<Image, &'static str> {
    const FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

    let size = faces[0].size();
    let mut data = Vec::new();
    for face in faces {
        if face.size() != size {
            return Err("its faces are different sizes");
        }
        let face = face.convert(FORMAT).ok_or("unsupported image format")?;
        data.extend_from_slice(face.data.as_deref().ok_or("image data unavailable")?);
    }

    let mut image = Image::new(
        Extent3d { width: size.x, height: size.y, depth_or_array_layers: 6 },
        TextureDimension::D2,
        data,
        FORMAT,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..default()
    });
    image.sampler = ImageSampler::linear();
    Ok(image)
}

/// Gives the sky materials the current level's skybox and the sky fog amount.
fn update_sky_materials(
    conn: Option<Res<Connection>>,
    skyboxes: Query<&MapSkybox>,
    client: Single<(&Registry, &CvarCache<SkyVars>), With<ClientRoot>>,
    mut materials: ResMut<Assets<QuakeSkyMaterial>>,
) {
    let skybox = conn
        .as_ref()
        .and_then(|conn| conn.client_state.as_ref())
        .and_then(|state| skyboxes.get(state.worldspawn).ok())
        .and_then(|skybox| skybox.cubemap.clone());

    let (registry, vars) = *client;
    let sky_fog = match vars.read(registry) {
        Ok(vars) => vars.r_skyfog.clamp(0., 1.),
        Err(e) => {
            error!("Could not read sky cvars: {e}");
            return;
        }
    };

    let has_skybox = skybox.is_some() as u32;
    let outdated = materials
        .iter()
        .filter(|(_, mat)| {
            mat.skybox != skybox || mat.has_skybox != has_skybox || mat.sky_fog != sky_fog
        })
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    for id in outdated {
        if let Some(mut mat) = materials.get_mut(id) {
            mat.skybox = skybox.clone();
            mat.has_skybox = has_skybox;
            mat.sky_fog = sky_fog;
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "sky", about = "Set the skybox, e.g. `sky mysky` for gfx/env/mysky*.tga")]
struct SkyCmd {
    /// The skybox, or `""` to use the map's sky texture.
    name: Option<String>,
}

pub fn register_commands(client: &mut EntityWorldMut) {
    client.command(
        |In((_, SkyCmd { name })): In<(Entity, SkyCmd)>,
         mut set_skybox: MessageWriter<SetSkybox>,
         conn: Option<Res<Connection>>,
         skyboxes: Query<&MapSkybox>| {
            match name {
                Some(name) => {
                    set_skybox.write(SetSkybox(Some(name)));
                    ExecResult::default()
                }
                None => {
                    let name = conn
                        .as_ref()
                        .and_then(|conn| conn.client_state.as_ref())
                        .and_then(|state| skyboxes.get(state.worldspawn).ok())
                        .and_then(|skybox| skybox.name.clone());
                    format!("skybox: {}", name.as_deref().unwrap_or("none")).into()
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(size: u32, color: [u8; 4]) -> Image {
        Image::new_fill(
            Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            TextureDimension::D2,
            &color,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::all(),
        )
    }

    #[test]
    fn stacks_faces_into_cubemap() {
        let faces = (0..6).map(|i| face(2, [i, 0, 0, 255])).collect::<Vec<_>>();
        let image = cubemap(&faces.iter().collect::<Vec<_>>()).unwrap();

        assert_eq!(image.texture_descriptor.size.depth_or_array_layers, 6);
        let data = image.data.unwrap();
        // Each layer is 2x2 RGBA texels, in face order.
        for (i, layer) in data.chunks(16).enumerate() {
            assert!(layer.chunks(4).all(|texel| texel == [i as u8, 0, 0, 255]));
        }
    }

    #[test]
    fn mismatched_faces_are_rejected() {
        let mut faces = (0..6).map(|_| face(2, [0; 4])).collect::<Vec<_>>();
        faces[3] = face(4, [0; 4]);
        assert!(cubemap(&faces.iter().collect::<Vec<_>>()).is_err());
    }
}

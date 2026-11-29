use bevy_app::{Plugin, PostUpdate};
use bevy_asset::{Asset, AssetApp, AssetLoader, Assets, Handle, RenderAssetUsages};
use bevy_ecs::{
    change_detection::Mut,
    component::Component,
    hierarchy::{ChildOf, Children},
    query::{Added, Changed},
    reflect::ReflectComponent,
    schedule::IntoScheduleConfigs as _,
    system::{EntityCommand, ParamSet, Query, Res},
    world::{EntityWorldMut, World},
};
use bevy_image::Image;
use bevy_log::error;
use bevy_materialize::{
    animation::{MaterialAnimations, NextAnimation},
    prelude::{GenericMaterial, GenericMaterial3d},
};
use bevy_math::{Rect, UVec2, Vec3};
use bevy_mesh::{Mesh, Mesh3d, PrimitiveTopology};
use bevy_pbr::{Lightmap, StandardMaterial};
use bevy_reflect::Reflect;
use bevy_render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_tasks::ConditionalSendFuture;
use bevy_transform::components::Transform;
use bevy_world_serialization::WorldAsset;
use seismon_utils::model::ModelFlags;
use serde::{Deserialize, Serialize};
use snafu::{OptionExt as _, Snafu};
use std::{cell::OnceCell, collections::HashSet, io};

pub use qbsp::Palette;

use crate::{
    anim::{AnimMeshFrame, AnimMeshes, MeshAnimPlayer},
    read::{Animation, Texture},
};

pub mod anim;
pub mod read;

#[non_exhaustive]
#[derive(Default)]
pub struct MdlPlugin {}

impl Plugin for MdlPlugin {
    fn build(&self, app: &mut bevy_app::App) {
        app.init_asset::<Mdl>()
            .init_asset::<AnimMeshes>()
            .register_type::<MdlSettings>()
            .register_type::<MeshAnimPlayer>()
            .register_type::<MdlFlagRocket>()
            .register_type::<MdlFlagGrenade>()
            .register_type::<MdlFlagGib>()
            .register_type::<MdlFlagRotate>()
            .register_type::<MdlFlagTracer>()
            .register_type::<MdlFlagZomgib>()
            .register_type::<MdlFlagTracer2>()
            .register_type::<MdlFlagTracer3>()
            .register_asset_loader(MdlLoader::default())
            .add_systems(
                PostUpdate,
                (propagate_mdl_settings, update_mdls, anim::animate_mesh_animations).chain(),
            );
    }
}

#[derive(Snafu, Debug)]
pub enum MdlFileError {
    #[snafu(display("No meshes"))]
    NoMeshes,
    #[snafu(display("No textures"))]
    NoSkins,
    #[snafu(context(false), display("I/O error: {source}"))]
    Io { source: io::Error },
    #[snafu(display("Invalid magic number: found {magic}, expected {}", read::MAGIC))]
    InvalidMagicNumber { magic: i32 },
    #[snafu(display("Unrecognized version: {version}"))]
    UnrecognizedVersion { version: i32 },
    #[snafu(display("Invalid texture width: {width}"))]
    InvalidTextureWidth { width: i32 },
    #[snafu(display("Invalid texture height: {height}"))]
    InvalidTextureHeight { height: i32 },
    #[snafu(display("Invalid vertex count: {count}"))]
    InvalidVertexCount { count: i32 },
    #[snafu(display("Invalid polygon count: {count}"))]
    InvalidPolygonCount { count: i32 },
    #[snafu(display("Invalid keyframe count: {count}"))]
    InvalidKeyframeCount { count: i32 },
    #[snafu(display("Invalid model flags: {flags:X?}"))]
    InvalidFlags { flags: i32 },
    #[snafu(display("Invalid texture kind: {kind}"))]
    InvalidTextureKind { kind: i32 },
    #[snafu(display("Invalid seam flag: {flag}"))]
    InvalidSeamFlag { flag: i32 },
    #[snafu(display("Invalid texture coordinates: {texcoord:?}"))]
    InvalidTexcoord { texcoord: [i32; 2] },
    #[snafu(display("Invalid front-facing flag: {flag}"))]
    InvalidFrontFacing { flag: i32 },
    #[snafu(display("Keyframe name too long: {name:?}"))]
    KeyframeNameTooLong { name: [u8; 16] },
    #[snafu(context(false), display("Non-UTF-8 keyframe name: {source}"))]
    NonUtf8KeyframeName { source: std::string::FromUtf8Error },
    #[snafu(display("Extra data found at end of file"))]
    Misaligned,
    #[snafu(display("Unknown error"))]
    Unknown,
}

// TODO: Use `DynamicComponent` so libraries can define their own flags.

#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagRocket;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagGrenade;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagGib;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagRotate;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagTracer;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagZomgib;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagTracer2;
#[derive(Component, Default, Reflect, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[reflect(Component)]
pub struct MdlFlagTracer3;

#[derive(Reflect, Hash, Clone, PartialEq, Eq)]
pub enum MdlFlag {
    Rocket(MdlFlagRocket),
    Grenade(MdlFlagGrenade),
    Gib(MdlFlagGib),
    Rotate(MdlFlagRotate),
    Tracer(MdlFlagTracer),
    Zomgib(MdlFlagZomgib),
    Tracer2(MdlFlagTracer2),
    Tracer3(MdlFlagTracer3),
}

impl EntityCommand for MdlFlag {
    type Out = ();

    fn apply(self, mut entity: EntityWorldMut) {
        match self {
            MdlFlag::Rocket(component) => entity.insert(component.clone()),
            MdlFlag::Grenade(component) => entity.insert(component.clone()),
            MdlFlag::Gib(component) => entity.insert(component.clone()),
            MdlFlag::Rotate(component) => entity.insert(component.clone()),
            MdlFlag::Tracer(component) => entity.insert(component.clone()),
            MdlFlag::Zomgib(component) => entity.insert(component.clone()),
            MdlFlag::Tracer2(component) => entity.insert(component.clone()),
            MdlFlag::Tracer3(component) => entity.insert(component.clone()),
        };
    }
}

/// A frame of an MDL (a single pose, or a group of poses that animate on their own).
#[derive(Reflect, Clone, Debug, PartialEq)]
pub struct MdlFrameInfo {
    /// The name of the frame (for a group, of its first pose).
    pub name: String,
    /// How long the frame lasts: the sum of a group's pose intervals, or 0 for a single pose.
    pub duration_secs: f32,
    /// The bounds of the frame, relative to the model's origin.
    pub min: Vec3,
    pub max: Vec3,
}

#[derive(Asset, Reflect)]
pub struct Mdl {
    radius: f32,
    frames: Vec<MdlFrameInfo>,
    transform: Transform,
    lightmap: Handle<Image>,
    textures: Vec<Handle<GenericMaterial>>,
    animations: Vec<Handle<AnimMeshes>>,
    flags: HashSet<MdlFlag>,
    default_mesh: Handle<Mesh>,
}

impl Mdl {
    /// The frames of the model, by frame number (`.frame`).
    pub fn frames(&self) -> &[MdlFrameInfo] {
        &self.frames
    }

    /// The bounds of every frame of the model, relative to its origin.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        self.frames
            .iter()
            .map(|frame| (frame.min, frame.max))
            .reduce(|(a_min, a_max), (b_min, b_max)| (a_min.min(b_min), a_max.max(b_max)))
    }
}

#[derive(Reflect, Default)]
pub struct MdlLoader {
    pub default_palette: Palette,
}

#[derive(Deserialize, Serialize, Default)]
pub struct MdlLoaderSettings {
    pub override_palette: Option<Palette>,
}

/// Converts palette-indexed texture data into an RGBA [`Image`].
///
/// If `transparent` is set, pixels with that palette index become fully transparent
/// (sprites use `0xff`). All other pixels are opaque.
pub fn palette_image(
    indices: &[u8],
    width: u32,
    height: u32,
    palette: &Palette,
    transparent: Option<u8>,
) -> Image {
    let data = indices
        .iter()
        .flat_map(|&i| {
            if Some(i) == transparent {
                [0; 4]
            } else {
                let [r, g, b] = palette.colors[i as usize];

                [r, g, b, 0xff]
            }
        })
        .collect();

    Image::new(
        Extent3d { width, height, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    )
}

async fn load_mdl(
    loader: &MdlLoader,
    reader: &mut dyn bevy_asset::io::Reader,
    settings: &MdlLoaderSettings,
    load_context: &mut bevy_asset::LoadContext<'_>,
) -> Result<Mdl, MdlFileError> {
    /// This seems to make the models the expected colour, while also preventing issues
    /// with `unlit: true` (particularly, exposure-independence). The lightmap exposure
    /// is taken from `bevy_trenchbroom`, since the exposure should match. It's unclear
    /// why `2` seems to be the value that looks the best on the models.
    ///
    /// > TODO: Revisit this and figure out how to calculate the best lightmap brightness
    const MDL_LIGHTMAP_COLOR: [u8; 4] = [2, 2, 2, 255];
    const TRENCHBROOM_LIGHTMAP_EXPOSURE: f32 = 10_000.;

    let raw = crate::read::load(reader).await.into_result()?;

    let textures = raw
        .textures()
        .iter()
        .enumerate()
        .filter_map(|(i, tex)| match tex {
            Texture::Static(static_texture) => {
                let img = load_context.add_labeled_asset(
                    format!("img{i}"),
                    palette_image(
                        static_texture.indices(),
                        raw.texture_width(),
                        raw.texture_height(),
                        settings.override_palette.as_ref().unwrap_or(&loader.default_palette),
                        None,
                    ),
                );
                let mat = load_context.add_labeled_asset(
                    format!("stdmat{i}"),
                    StandardMaterial {
                        perceptual_roughness: 1.,
                        lightmap_exposure: TRENCHBROOM_LIGHTMAP_EXPOSURE,
                        ..StandardMaterial::from(img)
                    },
                );

                Some(load_context.add_labeled_asset(format!("tex{i}"), GenericMaterial::new(mat)))
            }
            Texture::Animated(animated_texture) if animated_texture.frames().len() <= 1 => {
                let static_texture = animated_texture.frames().first()?;

                let img = load_context.add_labeled_asset(
                    format!("img{i}"),
                    palette_image(
                        static_texture.indices(),
                        raw.texture_width(),
                        raw.texture_height(),
                        settings.override_palette.as_ref().unwrap_or(&loader.default_palette),
                        None,
                    ),
                );
                let mat = load_context.add_labeled_asset(
                    format!("stdmat{i}"),
                    StandardMaterial {
                        perceptual_roughness: 1.,
                        lightmap_exposure: TRENCHBROOM_LIGHTMAP_EXPOSURE,
                        ..StandardMaterial::from(img)
                    },
                );

                Some(load_context.add_labeled_asset(format!("tex{i}"), GenericMaterial::new(mat)))
            }
            Texture::Animated(animated_texture) => {
                let first_frame_name = format!("tex{i}frame0");
                let first_frame_handle =
                    load_context.get_label_handle::<GenericMaterial>(&first_frame_name);

                let frames = animated_texture
                    .frames()
                    .iter()
                    .enumerate()
                    .map(|(frame_idx, tex)| {
                        let img = load_context.add_labeled_asset(
                            format!("img{i}frame{frame_idx}"),
                            palette_image(
                                tex.indices(),
                                raw.texture_width(),
                                raw.texture_height(),
                                settings
                                    .override_palette
                                    .as_ref()
                                    .unwrap_or(&loader.default_palette),
                                None,
                            ),
                        );

                        (
                            frame_idx,
                            tex,
                            load_context.add_labeled_asset(
                                format!("stdmat{i}frame{frame_idx}"),
                                StandardMaterial {
                                    perceptual_roughness: 1.,
                                    lightmap_exposure: TRENCHBROOM_LIGHTMAP_EXPOSURE,
                                    ..StandardMaterial::from(img)
                                },
                            ),
                        )
                    })
                    .collect::<Vec<_>>();

                let mut frames = frames.into_iter();

                let mut last_frame = frames
                    .next_back()
                    .map(|(frame_idx, frame, mat)| {
                        let mut mat = GenericMaterial::new(mat);
                        mat.set_property(
                            GenericMaterial::ANIMATION,
                            MaterialAnimations {
                                next: Some(NextAnimation {
                                    seconds: frame.duration().as_secs_f32(),
                                    material: first_frame_handle,
                                    state: Default::default(),
                                }),
                                images: None,
                            },
                        );

                        (frame_idx, mat)
                    })
                    .unwrap();

                for (frame_idx, frame, mat) in frames.rev() {
                    let (next_frame_idx, next_frame) = last_frame;

                    let next_frame_handle = load_context
                        .add_labeled_asset(format!("tex{i}frame{next_frame_idx}"), next_frame);

                    let mut mat = GenericMaterial::new(mat);
                    mat.set_property(
                        GenericMaterial::ANIMATION,
                        MaterialAnimations {
                            next: Some(NextAnimation {
                                seconds: frame.duration().as_secs_f32(),
                                material: next_frame_handle,
                                state: Default::default(),
                            }),
                            images: None,
                        },
                    );

                    last_frame = (frame_idx, mat);
                }

                let (_, first_frame) = last_frame;

                Some(load_context.add_labeled_asset(first_frame_name, first_frame))
            }
        })
        .collect();

    let mut default_mesh = OnceCell::<Handle<Mesh>>::new();

    let frame_info = raw
        .animations()
        .iter()
        .map(|anim| match anim {
            Animation::Static(mesh) => MdlFrameInfo {
                name: mesh.name().to_owned(),
                duration_secs: 0.,
                min: mesh.min(),
                max: mesh.max(),
            },
            Animation::Animated(group) => MdlFrameInfo {
                name: group.frames().first().map(|f| f.name().to_owned()).unwrap_or_default(),
                duration_secs: group.frames().iter().map(|f| f.duration().as_secs_f32()).sum(),
                min: group.min(),
                max: group.max(),
            },
        })
        .collect();

    let animations = raw
        .animations()
        .iter()
        .enumerate()
        .map(|(i, anim)| match anim {
            Animation::Static(raw_mesh) => {
                let mut mesh =
                    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);

                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_POSITION,
                    raw.polygons()
                        .iter()
                        .flat_map(|poly| poly.indices().map(|i| raw_mesh.vertices()[i as usize]))
                        .collect::<Vec<_>>(),
                );
                let uvs = raw
                    .polygons()
                    .iter()
                    .flat_map(|poly| {
                        poly.indices().map(|i| {
                            let coord = &raw.texcoords()[i as usize];
                            coord.to_bevy(
                                UVec2::new(raw.texture_width(), raw.texture_height()),
                                poly.faces_front(),
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs.clone());
                // TODO: Doesn't seem to be possible to configure lightmap UVs?
                mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, uvs);

                let mesh_handle = load_context.add_labeled_asset(format!("anim{i}mesh"), mesh);

                let _ = default_mesh.set(mesh_handle.clone());

                load_context.add_labeled_asset(
                    format!("anim{i}"),
                    AnimMeshes {
                        frames: vec![AnimMeshFrame {
                            duration_secs: f64::INFINITY,
                            mesh: mesh_handle,
                        }],
                    },
                )
            }
            Animation::Animated(animated_mesh) => {
                let frames = animated_mesh
                    .frames()
                    .iter()
                    .enumerate()
                    .map(|(frame_idx, raw_mesh)| {
                        let mut mesh = Mesh::new(
                            PrimitiveTopology::TriangleList,
                            RenderAssetUsages::RENDER_WORLD,
                        );

                        mesh.insert_attribute(
                            Mesh::ATTRIBUTE_POSITION,
                            raw.polygons()
                                .iter()
                                .flat_map(|poly| {
                                    poly.indices().map(|i| raw_mesh.vertices()[i as usize])
                                })
                                .collect::<Vec<_>>(),
                        );

                        let uvs = raw
                            .polygons()
                            .iter()
                            .flat_map(|poly| {
                                poly.indices().map(|i| {
                                    let coord = &raw.texcoords()[i as usize];
                                    coord.to_bevy(
                                        UVec2::new(raw.texture_width(), raw.texture_height()),
                                        poly.faces_front(),
                                    )
                                })
                            })
                            .collect::<Vec<_>>();
                        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs.clone());
                        // TODO: Doesn't seem to be possible to configure lightmap UVs?
                        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, uvs);

                        let mesh_handle = load_context
                            .add_labeled_asset(format!("anim{i}frame{frame_idx}"), mesh);

                        let _ = default_mesh.set(mesh_handle.clone());

                        AnimMeshFrame {
                            duration_secs: raw_mesh.duration().as_secs_f64(),
                            mesh: mesh_handle,
                        }
                    })
                    .collect();

                // TODO: Handle durations (this is only needed server-side)
                load_context.add_labeled_asset(format!("anim{i}"), AnimMeshes { frames })
            }
        })
        .collect();

    Ok(Mdl {
        // TODO: This should be shared between models, but it's such a small texture that it's
        // unlikely to be a problem.
        lightmap: load_context.add_labeled_asset(
            "lightmap".to_string(),
            Image::new(
                Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                TextureDimension::D2,
                MDL_LIGHTMAP_COLOR.into(),
                TextureFormat::Rgba8Unorm,
                RenderAssetUsages::RENDER_WORLD,
            ),
        ),
        transform: raw.transform(),
        radius: raw.radius(),
        frames: frame_info,
        default_mesh: default_mesh.take().context(NoMeshesSnafu)?,
        textures,
        animations,
        flags: raw
            .flags()
            .iter()
            .map(|flag| {
                if flag == ModelFlags::ROCKET {
                    MdlFlag::Rocket(Default::default())
                } else if flag == ModelFlags::GRENADE {
                    MdlFlag::Grenade(Default::default())
                } else if flag == ModelFlags::GIB {
                    MdlFlag::Gib(Default::default())
                } else if flag == ModelFlags::ROTATE {
                    MdlFlag::Rotate(Default::default())
                } else if flag == ModelFlags::TRACER {
                    MdlFlag::Tracer(Default::default())
                } else if flag == ModelFlags::ZOMGIB {
                    MdlFlag::Zomgib(Default::default())
                } else if flag == ModelFlags::TRACER2 {
                    MdlFlag::Tracer2(Default::default())
                } else if flag == ModelFlags::TRACER3 {
                    MdlFlag::Tracer3(Default::default())
                } else {
                    unreachable!("Programmer error (consider enumflags?)")
                }
            })
            .collect(),
    })
}

async fn load_mdl_as_scene(
    loader: &MdlLoader,
    reader: &mut dyn bevy_asset::io::Reader,
    settings: &MdlLoaderSettings,
    load_context: &mut bevy_asset::LoadContext<'_>,
) -> Result<WorldAsset, MdlFileError> {
    let mdl = load_mdl(loader, reader, settings, load_context).await?;

    let transform = mdl.transform;

    let anim_player = MeshAnimPlayer::new(mdl.animations.first().context(NoMeshesSnafu)?.clone());

    let texture = GenericMaterial3d(mdl.textures.first().context(NoSkinsSnafu)?.clone());

    let mesh = Mesh3d(Handle::default());

    let mut world = World::new();

    let lightmap = mdl.lightmap.clone();
    let flags = mdl.flags.clone();

    let mdl = load_context.add_labeled_asset("mdldata".to_owned(), mdl);

    let root = world
        .spawn((
            transform,
            CalculatedMdlSettings { frame: 0, skin: 0, mdl, cur_animation: 0, cur_skin: 0 },
            Lightmap {
                image: lightmap,
                uv_rect: Rect::new(0., 0., 1., 1.),
                bicubic_sampling: false,
            },
            anim_player,
            texture,
            mesh,
        ))
        .id();

    // Expose the model flags (trails, rotation) as marker components on the model's root entity,
    // which is a direct child of the entity the model is attached to.
    for flag in flags {
        flag.apply(world.entity_mut(root));
    }

    Ok(WorldAsset { world })
}

#[derive(Component, Reflect)]
#[reflect(Component)]
pub struct MdlSettings {
    pub frame: u8,
    pub skin: u8,
}

#[derive(Component, Reflect)]
#[reflect(Component)]
struct CalculatedMdlSettings {
    pub frame: u8,
    pub skin: u8,
    pub mdl: Handle<Mdl>,
    cur_animation: u8,
    cur_skin: u8,
}

/// Models which were spawned after their parent's settings last changed.
type NewlySpawned<'w, 's> = Query<
    'w,
    's,
    (&'static mut CalculatedMdlSettings, &'static ChildOf),
    Added<CalculatedMdlSettings>,
>;

pub(crate) fn propagate_mdl_settings(
    // TODO: This will propagate the wrong mdl settings in case multiple exist
    changed: Query<(&MdlSettings, &Children), Changed<MdlSettings>>,
    mdl_settings: Query<&MdlSettings>,
    mut calculated: ParamSet<(NewlySpawned, Query<&mut CalculatedMdlSettings>)>,
) {
    fn apply(new: &MdlSettings, mut calculated: Mut<CalculatedMdlSettings>) {
        if calculated.frame != new.frame || calculated.skin != new.skin {
            calculated.frame = new.frame;
            calculated.skin = new.skin;
        }
    }

    for (calculated, ChildOf(parent)) in &mut calculated.p0() {
        if let Ok(new_settings) = mdl_settings.get(*parent) {
            apply(new_settings, calculated);
        }
    }

    let mut calculated = calculated.p1();
    for (new_settings, children) in &changed {
        for &child in children {
            if let Ok(calculated) = calculated.get_mut(child) {
                apply(new_settings, calculated);
            }
        }
    }
}

fn update_mdls(
    entities: Query<
        (&mut CalculatedMdlSettings, &mut MeshAnimPlayer, &mut GenericMaterial3d),
        Changed<CalculatedMdlSettings>,
    >,
    mdls: Res<Assets<Mdl>>,
) {
    for (mut settings, mut player, mut mat) in entities {
        if settings.frame == settings.cur_animation && settings.skin == settings.cur_skin {
            continue;
        }

        let mdl = mdls.get(&settings.mdl).expect("Missing mdl");

        'set_anim: {
            if settings.frame != settings.cur_animation {
                let Some(anim_mesh) = mdl.animations.get(settings.frame as usize) else {
                    error!("Missing animation {}", settings.frame);
                    break 'set_anim;
                };

                settings.cur_animation = settings.frame;
                player.set_anim_meshes(anim_mesh.clone());
            }
        }

        'set_skin: {
            if settings.skin != settings.cur_skin {
                let Some(skin) = mdl.textures.get(settings.skin as usize) else {
                    error!("Missing skin {}", settings.skin);
                    break 'set_skin;
                };

                settings.cur_skin = settings.skin;
                mat.0 = skin.clone();
            }
        }
    }
}

impl AssetLoader for MdlLoader {
    type Asset = WorldAsset;
    type Settings = MdlLoaderSettings;
    type Error = MdlFileError;

    fn load(
        &self,
        reader: &mut dyn bevy_asset::io::Reader,
        settings: &Self::Settings,
        load_context: &mut bevy_asset::LoadContext,
    ) -> impl ConditionalSendFuture<Output = Result<Self::Asset, Self::Error>> {
        load_mdl_as_scene(self, reader, settings, load_context)
    }

    fn extensions(&self) -> &[&str] {
        &["mdl"]
    }
}

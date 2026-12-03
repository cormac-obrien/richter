use bevy_app::{Plugin, PostUpdate};
use bevy_asset::{
    Asset, AssetApp, AssetEvent, AssetId, AssetLoader, Assets, Handle, RenderAssetUsages,
};
use bevy_ecs::{
    change_detection::{DetectChanges as _, Mut},
    component::Component,
    entity::Entity,
    hierarchy::{ChildOf, Children},
    message::MessageReader,
    query::{Added, Changed, Has, Without},
    reflect::ReflectComponent,
    schedule::IntoScheduleConfigs as _,
    system::{Commands, EntityCommand, Local, ParamSet, Query, Res, ResMut},
    world::{EntityWorldMut, World},
};
use bevy_image::Image;
use bevy_log::debug;
use bevy_materialize::{
    animation::{MaterialAnimations, NextAnimation},
    prelude::{GenericMaterial, GenericMaterial3d},
};
use bevy_math::{Rect, UVec2, Vec3};
use bevy_mesh::{Mesh, Mesh3d, MeshTag};
use bevy_open_vat::{
    asset::RemapInfo,
    data::{VatAnimator, VatBlendData, VatInstanceData, VatMaterialReady},
    material::{OpenVatExtension, VatStandardMaterial},
    plugin::OpenVatPlugin,
};
use bevy_pbr::{ExtendedMaterial, Lightmap, StandardMaterial};
use bevy_reflect::Reflect;
use bevy_render::{
    render_resource::{Extent3d, TextureDimension, TextureFormat},
    storage::ShaderBuffer,
};
use bevy_tasks::ConditionalSendFuture;
use bevy_transform::components::Transform;
use bevy_world_serialization::WorldAsset;
use seismon_utils::model::ModelFlags;
use serde::{Deserialize, Serialize};
use snafu::{OptionExt as _, Snafu};
use std::{collections::HashSet, io};

pub use qbsp::Palette;

pub use crate::anim::{MdlAnimPlayer, MdlInterpolation, MdlNoLerp};

use crate::{
    anim::{MdlFrameAnim, MdlPose},
    read::{Animation, Texture},
    vat::pose_clip,
};

pub mod anim;
pub mod read;
pub mod vat;

#[non_exhaustive]
#[derive(Default)]
pub struct MdlPlugin {}

impl Plugin for MdlPlugin {
    fn build(&self, app: &mut bevy_app::App) {
        if !app.is_plugin_added::<OpenVatPlugin>() {
            app.add_plugins(OpenVatPlugin);
        }

        app.init_asset::<Mdl>()
            .register_type::<MdlSettings>()
            .register_type::<MdlAnimPlayer>()
            .register_type::<MdlInterpolation>()
            .register_type::<MdlNoLerp>()
            .init_resource::<MdlInterpolation>()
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
                (
                    propagate_mdl_settings,
                    sync_mdl_blend_shaders,
                    setup_mdl_vats,
                    update_mdls,
                    anim::animate_mdl_poses,
                )
                    .chain()
                    // Clip changes must be written to the instance buffers this frame.
                    .before(bevy_open_vat::system::update_instance_data),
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
    #[snafu(display(
        "Too many vertices for a vertex animation texture: {count} (max {})",
        vat::MAX_VAT_WIDTH
    ))]
    TooManyVertices { count: u32 },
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
    /// How long the frame lasts: the length of one cycle of a group's poses, or 0 for a single pose.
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
    /// Every VAT material of the model (all skins and skin animation frames), so that they can
    /// be switched to the blend shader together.
    materials: Vec<Handle<VatStandardMaterial>>,
    frame_anims: Vec<MdlFrameAnim>,
    flags: HashSet<MdlFlag>,
    mesh: Handle<Mesh>,
    vat_texture: Handle<Image>,
    remap: Handle<RemapInfo>,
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

    let vat = vat::build_vat(
        UVec2::new(raw.texture_width(), raw.texture_height()),
        raw.texcoords(),
        raw.polygons(),
        raw.animations(),
    )?;
    let vat_rows = vat.rows;
    let vat_texture = load_context.add_labeled_asset("vat".to_owned(), vat.image);
    let remap = load_context.add_labeled_asset("remap".to_owned(), vat.remap);
    let mesh = load_context.add_labeled_asset("mesh".to_owned(), vat.mesh);

    let palette = settings.override_palette.as_ref().unwrap_or(&loader.default_palette);

    // Every material gets its own instance buffer, as `bevy_open_vat` hands out instance slots
    // per material.
    let mut materials = Vec::new();
    let mut add_material = |load_context: &mut bevy_asset::LoadContext<'_>,
                        label: String,
                        indices: &[u8]|
     -> Handle<VatStandardMaterial> {
        let img = load_context.add_labeled_asset(
            format!("img{label}"),
            palette_image(indices, raw.texture_width(), raw.texture_height(), palette, None),
        );
        let instance = load_context.add_labeled_asset(
            format!("instances{label}"),
            ShaderBuffer::from(vec![VatInstanceData::default()]),
        );
        let blend = load_context.add_labeled_asset(
            format!("blend{label}"),
            ShaderBuffer::from(vec![VatBlendData::default()]),
        );
        let material = load_context.add_labeled_asset(
            format!("stdmat{label}"),
            ExtendedMaterial {
                base: StandardMaterial {
                    perceptual_roughness: 1.,
                    lightmap_exposure: TRENCHBROOM_LIGHTMAP_EXPOSURE,
                    ..StandardMaterial::from(img)
                },
                extension: OpenVatExtension {
                    vat_texture: vat_texture.clone(),
                    min_pos: Vec3::from(vat::VAT_MIN),
                    max_pos: Vec3::from(vat::VAT_MAX),
                    frame_count: vat_rows,
                    instance,
                    blend,
                    // Set by `sync_mdl_blend_shaders` once the model is loaded.
                    blending: false,
                },
            },
        );
        materials.push(material.clone());
        material
    };

    let textures = raw
        .textures()
        .iter()
        .enumerate()
        .filter_map(|(i, tex)| match tex {
            Texture::Static(static_texture) => {
                let mat = add_material(load_context, format!("{i}"), static_texture.indices());

                Some(load_context.add_labeled_asset(format!("tex{i}"), GenericMaterial::new(mat)))
            }
            Texture::Animated(animated_texture) if animated_texture.frames().len() <= 1 => {
                let static_texture = animated_texture.frames().first()?;
                let mat = add_material(load_context, format!("{i}"), static_texture.indices());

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
                        (
                            frame_idx,
                            tex,
                            add_material(
                                load_context,
                                format!("{i}frame{frame_idx}"),
                                tex.indices(),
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

    let frame_anims = raw
        .animations()
        .iter()
        .zip(&vat.frames)
        .enumerate()
        .map(|(i, (anim, &rows))| {
            let durations = match anim {
                Animation::Static(_) => vec![f64::INFINITY],
                Animation::Animated(group) => {
                    group.frames().iter().map(|f| f.duration().as_secs_f64()).collect()
                }
            };
            let poses = durations
                .into_iter()
                .enumerate()
                .map(|(pose, duration_secs)| MdlPose {
                    duration_secs,
                    clip: load_context.add_labeled_asset(
                        format!("frame{i}pose{pose}"),
                        pose_clip(rows.pose_row(pose)),
                    ),
                })
                .collect();

            MdlFrameAnim { rows, poses }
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
        mesh,
        vat_texture,
        remap,
        textures,
        materials,
        frame_anims,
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

    let texture = GenericMaterial3d(mdl.textures.first().context(NoSkinsSnafu)?.clone());

    let mesh = Mesh3d(mdl.mesh.clone());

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
            MdlAnimPlayer::new(0),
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
    pub frame: u32,
    pub skin: u32,
}

#[derive(Component, Reflect)]
#[reflect(Component)]
struct CalculatedMdlSettings {
    pub frame: u32,
    pub skin: u32,
    pub mdl: Handle<Mdl>,
    cur_animation: u32,
    cur_skin: u32,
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

/// Adds the `bevy_open_vat` components to newly spawned models.
///
/// These aren't reflected, so they can't be part of the model's [`WorldAsset`].
fn setup_mdl_vats(
    mut commands: Commands,
    entities: Query<(Entity, &CalculatedMdlSettings, Has<MdlNoLerp>), Without<VatAnimator>>,
    mdls: Res<Assets<Mdl>>,
    interp: Res<MdlInterpolation>,
) {
    for (entity, settings, no_lerp) in &entities {
        let Some(mdl) = mdls.get(&settings.mdl) else {
            continue;
        };
        let Some(clip) = mdl.frame_anims.first().and_then(|frame| frame.poses.first()) else {
            continue;
        };

        let mut animator =
            VatAnimator::new(mdl.remap.clone(), mdl.vat_texture.clone(), clip.clip.clone());
        animator.set_blending(interp.enabled && !no_lerp);

        commands.entity(entity).insert((
            animator,
            VatMaterialReady,
            MeshTag::new(0),
        ));
    }
}

/// Compiles the materials of every MDL with the blend shader while [`MdlInterpolation`] is
/// enabled, and without it (which is cheaper) otherwise.
///
/// The loader builds the materials itself, so `bevy_open_vat`'s per-animator material variants
/// don't apply to them. Instead, all MDL materials switch at once; a model with [`MdlNoLerp`]
/// then uses the blend shader with no blend layer.
fn sync_mdl_blend_shaders(
    interp: Res<MdlInterpolation>,
    mut events: MessageReader<AssetEvent<Mdl>>,
    mdls: Res<Assets<Mdl>>,
    mut materials: ResMut<Assets<VatStandardMaterial>>,
) {
    let mut sync = |mdl: &Mdl| {
        for handle in &mdl.materials {
            if materials.get(handle).is_some_and(|mat| mat.extension.blending != interp.enabled)
                && let Some(mut mat) = materials.get_mut(handle)
            {
                mat.extension.blending = interp.enabled;
            }
        }
    };

    if interp.is_changed() {
        events.clear();
        mdls.iter().for_each(|(_, mdl)| sync(mdl));
    } else {
        for event in events.read() {
            if let AssetEvent::Added { id } | AssetEvent::Modified { id } = event
                && let Some(mdl) = mdls.get(*id)
            {
                sync(mdl);
            }
        }
    }
}

/// Out-of-range frames and skins that have already been logged, so that an entity animating
/// through them doesn't log every frame.
type LoggedInvalid = HashSet<(AssetId<Mdl>, &'static str, u32)>;

fn update_mdls(
    entities: Query<
        (&mut CalculatedMdlSettings, &mut MdlAnimPlayer, &mut GenericMaterial3d),
        Changed<CalculatedMdlSettings>,
    >,
    mdls: Res<Assets<Mdl>>,
    mut logged: Local<LoggedInvalid>,
) {
    for (mut settings, mut player, mut mat) in entities {
        if settings.frame == settings.cur_animation && settings.skin == settings.cur_skin {
            continue;
        }

        let mdl = mdls.get(&settings.mdl).expect("Missing mdl");
        let handle = settings.mdl.clone();
        let mut log_invalid = |kind: &'static str, value: u32| {
            if logged.insert((handle.id(), kind, value)) {
                let path = handle.path().map(|p| p.to_string()).unwrap_or_default();
                debug!("No such {kind} {value} in {path}, using {kind} 0");
            }
        };

        // Like Quake, an out-of-range frame or skin falls back to 0. The requested value is still
        // recorded so that it isn't retried (and logged) every time the settings change.
        if settings.frame != settings.cur_animation {
            let frame = if mdl.frame_anims.get(settings.frame as usize).is_some() {
                settings.frame
            } else {
                log_invalid("frame", settings.frame);
                0
            };

            settings.cur_animation = settings.frame;
            player.select_frame(frame as usize);
        }

        if settings.skin != settings.cur_skin {
            let skin = mdl.textures.get(settings.skin as usize).or_else(|| {
                log_invalid("skin", settings.skin);
                mdl.textures.first()
            });

            if let Some(skin) = skin {
                mat.0 = skin.clone();
            }
            settings.cur_skin = settings.skin;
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

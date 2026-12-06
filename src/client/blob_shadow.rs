//! Each model gets a box under its feet, drawn with [`BlobShadowMaterial`], which darkens the
//! surfaces inside it using the camera's depth prepass. There are two kinds of shadow:
//!
//! - [`ShadowMode::Ellipsoid`]: ellipsoid shadow which roughly approximates expected shadow direction
//!   based on the lightgrid (if the map has one). Requires `r_shadows 2`.
//! - [`ShadowMode::Blob`]: basic soft circle straight down, like in Half-Life. This is the fallback
//!   when models aren't lit by a light grid ([`MdlFlatLighting`]) or when `r_shadows` is `1`.
//!
//! MDLs and brush models from their own BSP files ([`ItemBrushModel`]s, like ammo boxes) cast
//! shadows. Models that are >50% fullbright (e.g. torches) are light sources rather than lit
//! objects, so they don't. Kinda janky but seems to look good.

use bevy::{
    asset::{AssetPath, embedded_asset, embedded_path},
    camera::{primitives::Aabb, visibility::VisibilitySystems},
    ecs::system::SystemParam,
    math::Affine3A,
    mesh::{MeshTag, MeshVertexBufferLayoutRef},
    pbr::{Material, MaterialPipeline, MaterialPipelineKey, MaterialPlugin},
    prelude::*,
    render::render_resource::{
        AsBindGroup, CompareFunction, Face, RenderPipelineDescriptor, ShaderType,
        SpecializedMeshPipelineError,
    },
    shader::ShaderRef,
    transform::TransformSystems,
};
use bevy_mod_commands::{CvarCache, Registry};
use bevy_mod_mdl::{CalculatedMdlSettings, Mdl, MdlFlatLighting};
use serde::Deserialize;

use qbsp::data::bspx::BspxData;
use seismon_bsp::{bsp::Bsp, geometry::BrushGeometry};

use super::{
    ClientRoot, Connection, ServerMessageSystems,
    brush_model_lighting::ItemBrushModel,
    state::{ViewModel, Worldspawn},
};

/// How far above a model's feet the shadow box reaches, in Quake units. Allows shadows to cast
/// 1 step above the model's base.
const SHADOW_START_HEIGHT: f32 = 8.;

/// How far below a model's feet its shadow reaches, in Quake units. The shadow fades out over
/// this distance.
const SHADOW_FADE_DIST: f32 = 56.;

const SHADOW_HEIGHT: f32 = SHADOW_START_HEIGHT + SHADOW_FADE_DIST;

/// Models with more than this fraction of fullbright texels don't cast shadows.
const MAX_FULLBRIGHT_FRACTION: f32 = 0.5;

/// The shadow's radius, as a fraction of the model's frame size.
// TODO: Make this a cvar
const RADIUS_SCALE: f32 = 0.9;

/// Which kind of shadow models cast. See the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowMode {
    Blob,
    Ellipsoid,
}

impl ShadowMode {
    /// The mode chosen by `r_shadows`, or `None` for no shadows. Ellipsoid shadows need the
    /// light grid, so they fall back to blobs when models aren't lit by it.
    fn new(vars: &ShadowVars, flat_lighting: &MdlFlatLighting) -> Option<Self> {
        if vars.r_shadows <= 0. {
            None
        } else if vars.r_shadows >= 2. && !flat_lighting.enabled {
            Some(Self::Ellipsoid)
        } else {
            Some(Self::Blob)
        }
    }

    /// The half-width of the shadow box, relative to the shadow's radius.
    fn spread(self) -> f32 {
        match self {
            Self::Blob => 1.,
            // Since the ellipsoid shadows are directional, we expand the box so
            // that it can tilt.
            Self::Ellipsoid => 4.,
        }
    }

    /// The `mode` value of [`BlobShadowParams`].
    fn shader_value(self) -> u32 {
        match self {
            Self::Blob => 0,
            Self::Ellipsoid => 1,
        }
    }
}

pub(crate) struct BlobShadowPlugin;

impl Plugin for BlobShadowPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "blob_shadow.wesl");

        app.add_plugins(MaterialPlugin::<BlobShadowMaterial>::default())
            .add_systems(Startup, init_blob_shadow_assets)
            .add_systems(
                Update,
                (update_shadow_material, spawn_blob_shadows).after(ServerMessageSystems),
            )
            .add_systems(
                PostUpdate,
                place_blob_shadows
                    .after(TransformSystems::Propagate)
                    .before(VisibilitySystems::VisibilityPropagate),
            );
    }
}

#[derive(Deserialize, Clone, Copy, Debug)]
pub struct ShadowVars {
    /// 0: no shadows, 1: blob shadows, 2: ellipsoid shadows if lightgrid available, blob shadows otherwise.
    pub r_shadows: f32,
    /// The darkness at the centre of a shadow, from 0 to 1.
    pub r_shadowalpha: f32,
}

/// Draws a soft shadow inside the box of its mesh. See the [module docs](self).
#[derive(Asset, AsBindGroup, TypePath, Clone, Debug)]
pub struct BlobShadowMaterial {
    #[uniform(0)]
    pub params: BlobShadowParams,
}

#[derive(ShaderType, Clone, Copy, Debug, PartialEq)]
pub struct BlobShadowParams {
    /// The darkness at the centre of the shadow, from 0 to 1.
    pub opacity: f32,
    /// The height of the model's feet in the box's local space (-0.5 to 0.5).
    pub feet_z: f32,
    /// [`ShadowMode::shader_value`].
    pub mode: u32,
    /// [`ShadowMode::spread`].
    pub spread: f32,
    /// How far the light grid is sampled either side of a model along Quake's X and Y axes, to
    /// find which way the light gets brighter: one grid cell, in world units.
    pub gradient_offset: Vec2,
}

impl Material for BlobShadowMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("blob_shadow.wesl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    // The shadow draws over the depth prepass, so it mustn't be part of it.
    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        // Drawing the back faces covers every pixel whose surface could be inside the box, even
        // when the camera is inside it. The surfaces themselves are found in the fragment shader.
        descriptor.primitive.cull_mode = Some(Face::Front);
        if let Some(depth_stencil) = &mut descriptor.depth_stencil {
            depth_stencil.depth_compare = Some(CompareFunction::Always);
            depth_stencil.depth_write_enabled = Some(false);
        }

        Ok(())
    }
}

#[derive(Resource)]
struct BlobShadowAssets {
    mesh: Handle<Mesh>,
    material: Handle<BlobShadowMaterial>,
}

fn init_blob_shadow_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<BlobShadowMaterial>>,
) {
    commands.insert_resource(BlobShadowAssets {
        mesh: meshes.add(Cuboid::from_length(1.)),
        material: materials.add(BlobShadowMaterial {
            params: BlobShadowParams {
                opacity: 0.,
                feet_z: 0.5 - SHADOW_START_HEIGHT / SHADOW_HEIGHT,
                mode: ShadowMode::Blob.shader_value(),
                spread: ShadowMode::Blob.spread(),
                gradient_offset: Vec2::ZERO,
            },
        }),
    });
}

/// The blob shadow of a model's root entity (the entity with [`CalculatedMdlSettings`]).
#[derive(Component, Debug)]
#[relationship(relationship_target = BlobShadows)]
pub struct BlobShadowOf(pub Entity);

#[derive(Component, Debug)]
#[relationship_target(relationship = BlobShadowOf, linked_spawn)]
pub struct BlobShadows(Vec<Entity>);

/// Stops a model from casting a blob shadow.
#[derive(Component, Debug, Default)]
pub struct NoBlobShadow;

fn shadow_vars(client: &(&Registry, &CvarCache<ShadowVars>)) -> Option<ShadowVars> {
    let (registry, vars) = *client;
    match vars.read(registry) {
        Ok(vars) => Some(vars),
        Err(e) => {
            error!("Could not read shadow cvars: {e}");
            None
        }
    }
}

/// The spacing of the BSP's light grid cells, in Quake units, from the same light grid that
/// `seismon_bsp` makes the irradiance volume from (`LIGHTGRIDS` if there is one, else
/// `LIGHTGRID_OCTREE`).
fn light_grid_step(bspx: &BspxData) -> Option<Vec3> {
    bspx.light_grids
        .as_ref()
        .and_then(|grids| grids.first())
        .map(|grid| grid.step)
        .or_else(|| bspx.light_grid_octree.as_ref().map(|grid| grid.step))
}

fn update_shadow_material(
    client: Single<(&Registry, &CvarCache<ShadowVars>), With<ClientRoot>>,
    flat_lighting: Res<MdlFlatLighting>,
    conn: Option<Res<Connection>>,
    worldspawns: Query<(&Worldspawn, &GlobalTransform)>,
    bsps: Res<Assets<Bsp>>,
    assets: Res<BlobShadowAssets>,
    mut materials: ResMut<Assets<BlobShadowMaterial>>,
) {
    let Some(vars) = shadow_vars(&client) else { return };
    let mode = ShadowMode::new(&vars, &flat_lighting).unwrap_or(ShadowMode::Blob);

    // Shadows are in Quake space under the worldspawn, which scales it into world space. Without
    // a light grid, shadows are blobs, which don't use the offset.
    let gradient_offset = conn
        .as_ref()
        .and_then(|conn| conn.client_state.as_ref())
        .and_then(|state| worldspawns.get(state.worldspawn).ok())
        .and_then(|(worldspawn, global)| {
            let step = light_grid_step(&bsps.get(&worldspawn.bsp)?.data.bspx)?;
            Some(step.truncate() * global.affine().matrix3.x_axis.length())
        })
        .unwrap_or(Vec2::ZERO);

    let Some(current) = materials.get(&assets.material).map(|mat| mat.params) else { return };
    let params = BlobShadowParams {
        opacity: vars.r_shadowalpha.clamp(0., 1.),
        mode: mode.shader_value(),
        spread: mode.spread(),
        gradient_offset,
        ..current
    };
    if params != current
        && let Some(mut mat) = materials.get_mut(&assets.material)
    {
        mat.params = params;
    }
}

/// Gives each model in the world a shadow, once the model has loaded.
#[expect(clippy::type_complexity, reason = "Bevy queries")]
#[expect(clippy::too_many_arguments, reason = "Bevy system")]
fn spawn_blob_shadows(
    mut commands: Commands,
    conn: Option<Res<Connection>>,
    assets: Res<BlobShadowAssets>,
    mdls: Res<Assets<Mdl>>,
    models: Query<(Entity, &CalculatedMdlSettings), (Without<BlobShadows>, Without<NoBlobShadow>)>,
    brush_models: Query<
        Entity,
        (With<ItemBrushModel>, Without<BlobShadows>, Without<NoBlobShadow>),
    >,
    ancestors: Query<&ChildOf>,
    view_models: Query<(), With<ViewModel>>,
) {
    let Some(worldspawn) =
        conn.as_ref().and_then(|conn| conn.client_state.as_ref()).map(|state| state.worldspawn)
    else {
        return;
    };

    // The shadow is placed in Quake space by `place_blob_shadows`, so it lives under the
    // worldspawn rather than under the model (which may be rotated and scaled).
    let spawn_shadow = |commands: &mut Commands, model| {
        commands.spawn((
            Name::new("Blob Shadow"),
            BlobShadowOf(model),
            ChildOf(worldspawn),
            Mesh3d(assets.mesh.clone()),
            MeshMaterial3d(assets.material.clone()),
            MeshTag::new(0),
            Transform::default(),
            Visibility::Hidden,
        ));
    };

    for model in &brush_models {
        spawn_shadow(&mut commands, model);
    }

    for (model, settings) in &models {
        let Some(mdl) = mdls.get(settings.mdl()) else { continue };

        let is_view_model =
            ancestors.iter_ancestors(model).any(|ancestor| view_models.contains(ancestor));
        if is_view_model || mdl.fullbright_fraction() > MAX_FULLBRIGHT_FRACTION {
            commands.entity(model).insert(NoBlobShadow);
            continue;
        }

        spawn_shadow(&mut commands, model);
    }
}

/// The models that cast shadows, and their bounds.
#[derive(SystemParam)]
#[expect(clippy::type_complexity, reason = "Bevy queries")]
struct ShadowCasters<'w, 's> {
    mdls: Res<'w, Assets<Mdl>>,
    models: Query<
        'w,
        's,
        (&'static GlobalTransform, &'static CalculatedMdlSettings, &'static InheritedVisibility),
    >,
    brush_models: Query<
        'w,
        's,
        (&'static GlobalTransform, &'static InheritedVisibility),
        (With<ItemBrushModel>, Without<BlobShadowOf>),
    >,
    children: Query<'w, 's, &'static Children>,
    brush_meshes: Query<
        'w,
        's,
        (&'static Aabb, &'static GlobalTransform),
        (With<BrushGeometry>, Without<BlobShadowOf>),
    >,
}

impl ShadowCasters<'_, '_> {
    /// The model's global transform, and the bounds of what it currently shows in its local
    /// space, if it's visible.
    fn get(&self, model: Entity) -> Option<(Affine3A, Vec3, Vec3)> {
        if let Ok((global, settings, visibility)) = self.models.get(model) {
            if !visibility.get() {
                return None;
            }
            let mdl = self.mdls.get(settings.mdl())?;
            let (min, max) = mdl
                .frames()
                .get(settings.frame() as usize)
                .map(|frame| (frame.min, frame.max))
                .or_else(|| mdl.bounds())?;
            return Some((global.affine(), min, max));
        }

        // An item's meshes are in its model's scene, under the item's entity.
        let (global, visibility) = self.brush_models.get(model).ok()?;
        if !visibility.get() {
            return None;
        }
        let model_from_world = global.affine().inverse();
        let (min, max) = self
            .children
            .iter_descendants(model)
            .filter_map(|descendant| self.brush_meshes.get(descendant).ok())
            .flat_map(|(aabb, mesh_global)| {
                let model_from_mesh = model_from_world * mesh_global.affine();
                let (min, max) = (Vec3::from(aabb.min()), Vec3::from(aabb.max()));
                [
                    Vec3::new(min.x, min.y, min.z),
                    Vec3::new(max.x, min.y, min.z),
                    Vec3::new(min.x, max.y, min.z),
                    Vec3::new(max.x, max.y, min.z),
                    Vec3::new(min.x, min.y, max.z),
                    Vec3::new(max.x, min.y, max.z),
                    Vec3::new(min.x, max.y, max.z),
                    Vec3::new(max.x, max.y, max.z),
                ]
                .map(|corner| model_from_mesh.transform_point3(corner))
            })
            .fold(None, |bounds: Option<(Vec3, Vec3)>, point| {
                Some(bounds.map_or((point, point), |(min, max)| (min.min(point), max.max(point))))
            })?;
        Some((global.affine(), min, max))
    }
}

/// A model's shadow box, in Quake space.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ShadowBox {
    transform: Transform,
    /// The model's half-height, in the box's local units (the box is 1 unit tall). With the box's
    /// half-width (`0.5 / spread` in local units), this gives the ellipsoid of
    /// [`ShadowMode::Ellipsoid`], which sits on the model's feet.
    half_height: f32,
}

impl ShadowBox {
    /// The [`MeshTag`] that passes [`Self::half_height`] to the shader.
    fn mesh_tag(&self) -> MeshTag {
        MeshTag::new(self.half_height.to_bits())
    }
}

/// Where a model's shadow box goes, in Quake space.
///
/// `quake_from_model` maps the model's mesh space (its root entity's local space) to Quake space,
/// and `min`/`max` are the bounds of its current frame in mesh space. The box's half-width is
/// `spread` times the shadow's radius.
fn shadow_box(quake_from_model: Affine3A, min: Vec3, max: Vec3, spread: f32) -> ShadowBox {
    let corners = [
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(max.x, max.y, max.z),
    ];
    let heights = corners.map(|corner| quake_from_model.transform_point3(corner).z);
    let feet = heights.iter().copied().fold(f32::INFINITY, f32::min);
    let top = heights.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let centre = quake_from_model.transform_point3((min + max) / 2.);

    // The model's size along its own horizontal axes, so the shadow doesn't grow as it turns.
    let half_extents = (max - min) / 2.;
    let half_x = quake_from_model.matrix3.x_axis.length() * half_extents.x;
    let half_y = quake_from_model.matrix3.y_axis.length() * half_extents.y;
    let radius = (half_x + half_y) / 2. * RADIUS_SCALE;

    let width = radius * 2. * spread;
    ShadowBox {
        transform: Transform {
            translation: Vec3::new(
                centre.x,
                centre.y,
                feet + SHADOW_START_HEIGHT - SHADOW_HEIGHT / 2.,
            ),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(width, width, SHADOW_HEIGHT),
        },
        half_height: (top - feet) / 2. / SHADOW_HEIGHT,
    }
}

/// Moves each shadow under its model. This runs after transform propagation so that the shadow
/// is under the position for this frame.
#[expect(clippy::type_complexity, reason = "Bevy queries")]
fn place_blob_shadows(
    client: Single<(&Registry, &CvarCache<ShadowVars>), With<ClientRoot>>,
    flat_lighting: Res<MdlFlatLighting>,
    casters: ShadowCasters,
    parents: Query<&GlobalTransform, Without<BlobShadowOf>>,
    mut shadows: Query<
        (
            &BlobShadowOf,
            &ChildOf,
            &mut Transform,
            &mut GlobalTransform,
            &mut MeshTag,
            &mut Visibility,
        ),
        (Without<CalculatedMdlSettings>, Without<ItemBrushModel>),
    >,
) {
    let mode = shadow_vars(&client).and_then(|vars| ShadowMode::new(&vars, &flat_lighting));

    for (
        BlobShadowOf(model),
        ChildOf(parent),
        mut transform,
        mut global,
        mut tag,
        mut visibility,
    ) in &mut shadows
    {
        // Disabled models (and their shadows' parents) aren't matched, so their shadows hide.
        let placed = mode
            .and_then(|mode| Some((mode, casters.get(*model)?, parents.get(*parent).ok()?)))
            .map(|(mode, (model_global, min, max), parent_global)| {
                let quake_from_model = parent_global.affine().inverse() * model_global;
                let shadow = shadow_box(quake_from_model, min, max, mode.spread());
                (shadow, parent_global.mul_transform(shadow.transform))
            });

        let new_visibility = if let Some((shadow, new_global)) = placed {
            transform.set_if_neq(shadow.transform);
            global.set_if_neq(new_global);
            tag.set_if_neq(shadow.mesh_tag());
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        visibility.set_if_neq(new_visibility);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONSTER_MIN: Vec3 = Vec3::new(-16., -16., -24.);
    const MONSTER_MAX: Vec3 = Vec3::new(16., 16., 32.);

    #[test]
    fn shadow_is_under_the_feet() {
        let at = Vec3::new(100., 200., 300.);

        let shadow =
            shadow_box(Affine3A::from_translation(at), MONSTER_MIN, MONSTER_MAX, 1.).transform;

        let top = shadow.translation.z + shadow.scale.z / 2.;
        let bottom = shadow.translation.z - shadow.scale.z / 2.;
        assert_eq!(top, at.z - 24. + SHADOW_START_HEIGHT);
        assert_eq!(bottom, at.z - 24. - SHADOW_FADE_DIST);
        assert_eq!(shadow.translation.truncate(), at.truncate());
        assert_eq!(shadow.scale.x, 32. * RADIUS_SCALE);
        assert_eq!(shadow.rotation, Quat::IDENTITY);
    }

    #[test]
    fn shadow_size_does_not_change_as_the_model_turns() {
        let min = Vec3::new(-10., -20., 0.);
        let max = Vec3::new(10., 20., 50.);

        let facing = shadow_box(Affine3A::IDENTITY, min, max, 1.);
        let turned = shadow_box(Affine3A::from_rotation_z(1.), min, max, 1.);

        assert!((facing.transform.scale - turned.transform.scale).abs().max_element() < 1e-4);
        assert!((facing.half_height - turned.half_height).abs() < 1e-4);
    }

    #[test]
    fn shadow_follows_mesh_scale_and_offset() {
        let quake_from_model = Affine3A::from_scale_rotation_translation(
            Vec3::new(0.5, -0.5, 0.25),
            Quat::IDENTITY,
            Vec3::new(-32., 32., -24.),
        );
        let min = Vec3::ZERO;
        let max = Vec3::splat(128.);

        let shadow = shadow_box(quake_from_model, min, max, 1.);

        let top = shadow.transform.translation.z + shadow.transform.scale.z / 2.;
        assert_eq!(top, -24. + SHADOW_START_HEIGHT);
        assert_eq!(shadow.transform.translation.truncate(), Vec2::ZERO);
        assert_eq!(shadow.transform.scale.x, 64. * RADIUS_SCALE);
        assert_eq!(shadow.half_height, 16. / SHADOW_HEIGHT);
    }

    #[test]
    fn spread_widens_the_box_but_not_the_ellipsoid() {
        let narrow = shadow_box(Affine3A::IDENTITY, MONSTER_MIN, MONSTER_MAX, 1.);
        let wide = shadow_box(Affine3A::IDENTITY, MONSTER_MIN, MONSTER_MAX, 4.);

        assert_eq!(wide.transform.scale.x, narrow.transform.scale.x * 4.);
        assert_eq!(wide.transform.scale.z, narrow.transform.scale.z);
        assert_eq!(wide.half_height, narrow.half_height);
        assert_eq!(narrow.half_height, 28. / SHADOW_HEIGHT);
    }

    #[test]
    fn mesh_tag_round_trips_the_half_height() {
        let shadow = shadow_box(Affine3A::IDENTITY, MONSTER_MIN, MONSTER_MAX, 4.);
        assert_eq!(f32::from_bits(shadow.mesh_tag().value), shadow.half_height);
    }

    #[test]
    fn ellipsoid_shadows_fall_back_to_blobs_without_light_grids() {
        let vars = |r_shadows| ShadowVars { r_shadows, r_shadowalpha: 0.35 };
        let grid = MdlFlatLighting { enabled: false };
        let flat = MdlFlatLighting { enabled: true };

        assert_eq!(ShadowMode::new(&vars(0.), &grid), None);
        assert_eq!(ShadowMode::new(&vars(1.), &grid), Some(ShadowMode::Blob));
        assert_eq!(ShadowMode::new(&vars(2.), &grid), Some(ShadowMode::Ellipsoid));
        assert_eq!(ShadowMode::new(&vars(2.), &flat), Some(ShadowMode::Blob));
    }
}

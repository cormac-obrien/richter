//! Drawing full CSQC's entities: `addentity` and `addentities` take snapshots of entities'
//! render fields ([`SceneEntity`], like FTEQW's `CopyCSQCEdictToEntity`), which
//! [`render_csqc_entities`] shows with a pool of Bevy entities that is kept between frames (models
//! are instantiated asynchronously, so they can't be respawned every frame).
//!
//! Only the model, position, orientation, scale, frame and skin are drawn, as for the engine's
//! own entities: `alpha`, `colormap`, `frame2`/`lerpfrac`, `effects` and most render flags are
//! ignored.

use std::sync::atomic::{AtomicBool, Ordering};

use bevy::{
    camera::visibility::RenderLayers,
    prelude::*,
    world_serialization::{WorldAsset, WorldAssetRoot},
};
use bevy_mod_mdl::MdlSettings;
use bevy_mod_scripting::bindings::InteropError;
use seismon_utils::QAngles;

use super::{
    Csqc, CsqcMode, models,
    scene::CsqcScene,
    storage::{CsqcEdicts, CsqcFields, CsqcStorage, csqc_storage},
};
use crate::{
    client::{Connection, OVERLAY_RENDER_LAYER},
    common::qc::{QcStorageImpl as _, QcValue, QcVm, qc_error},
};

/// `addentities` masks (FTEQW's `MASK_*`).
pub mod mask {
    /// The engine's entities (FTEQW's `MASK_DELTA`).
    pub const ENGINE: i32 = 1;
    /// The engine's view model (FTEQW's `MASK_STDVIEWMODEL`).
    pub const VIEWMODEL: i32 = 2;
}

/// `renderflags` (FTEQW's `CSQCRF_*`).
pub mod rf {
    /// Positioned relative to the view, and drawn over the world like the view model.
    pub const VIEWMODEL: i32 = 1;
    /// Only drawn in mirrors, so never drawn.
    pub const EXTERNALMODEL: i32 = 2;
    pub const DEPTHHACK: i32 = 4;
    pub const ADDITIVE: i32 = 8;
    /// Oriented by `v_forward`, `v_right` and `v_up` instead of `angles`.
    pub const USEAXIS: i32 = 16;
}

/// How deep `tag_entity` attachments are followed.
const MAX_ATTACHMENT_DEPTH: usize = 8;

/// A CSQC entity as it was added to the scene.
#[derive(Debug, Clone)]
pub struct SceneEntity {
    pub model: Handle<WorldAsset>,
    /// In the world, or relative to the view (Quake axes: x forward, y left, z up) if
    /// [`Self::view_model`].
    pub transform: Transform,
    pub frame: u8,
    pub skin: u8,
    pub view_model: bool,
}

/// The entities that `makestatic` made static, which are drawn every frame that the world is.
#[derive(Resource, Debug, Default)]
pub struct CsqcStatics(pub Vec<SceneEntity>);

/// The Bevy entities that show [`SceneEntity`]s, which are reused each frame.
#[derive(Resource, Debug, Default)]
pub struct CsqcRenderPool(pub Vec<Entity>);

/// A pooled entity that shows a [`SceneEntity`].
#[derive(Component, Debug)]
pub struct CsqcRenderEntity;

/// An engine entity that has been hidden because full CSQC didn't add the engine's entities.
#[derive(Component, Debug)]
pub struct CsqcHiddenEngineEntity;

fn warn_once(warned: &AtomicBool, msg: impl FnOnce() -> String) {
    if !warned.swap(true, Ordering::Relaxed) {
        warn!("{}", msg());
    }
}

fn vector_global(world: &World, storage: &CsqcStorage, name: &str) -> Vec3 {
    match storage.get_global(world, name) {
        Ok(QcValue::Vector(v)) => v,
        _ => Vec3::ZERO,
    }
}

/// The transform of `entity` from its own fields, without its attachment.
fn own_transform(world: &World, storage: &CsqcStorage, fields: &CsqcFields) -> Transform {
    let hot = storage.hot();
    let origin = fields.vec3(hot.origin);
    if fields.float(hot.renderflags) as i32 & rf::USEAXIS != 0 {
        let forward = vector_global(world, storage, "v_forward");
        let left = -vector_global(world, storage, "v_right");
        let up = vector_global(world, storage, "v_up");
        return Transform::from_matrix(Mat4::from_cols(
            forward.extend(0.),
            left.extend(0.),
            up.extend(0.),
            origin.extend(1.),
        ));
    }

    let angles = fields.vec3(hot.angles);
    let scale = match fields.float(hot.scale) {
        0. => 1.,
        scale => scale,
    };
    Transform {
        translation: origin,
        rotation: QAngles { pitch_deg: angles.x, yaw_deg: angles.y, roll_deg: angles.z }.into(),
        scale: Vec3::splat(scale),
    }
}

/// A snapshot of `entity`'s render fields, or `None` if it isn't drawn (it has no loaded model,
/// or it's only drawn in mirrors).
pub fn snapshot(
    world: &World,
    root: Entity,
    storage: &CsqcStorage,
    entity: Entity,
) -> Option<SceneEntity> {
    let hot = storage.hot();
    let fields = world.get::<CsqcFields>(entity)?;
    let model = models::model_handle(world, root, fields.float(hot.modelindex) as i32)?;
    let flags = fields.float(hot.renderflags) as i32;
    if flags & rf::EXTERNALMODEL != 0 {
        return None;
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if flags & (rf::DEPTHHACK | rf::ADDITIVE) != 0 {
        warn_once(&WARNED, || format!("CSQC render flags {flags} aren't supported"));
    }

    let mut transform = own_transform(world, storage, fields);
    let mut view_model = flags & rf::VIEWMODEL != 0;

    // `setattachment`: the entity is relative to its tag entity (as in DarkPlaces).
    let tag_slot = storage.field_slot("tag_entity");
    let mut tag = fields.entity(tag_slot, root);
    for _ in 0..MAX_ATTACHMENT_DEPTH {
        let Some(tag_fields) =
            tag.filter(|&tag| tag != root).and_then(|tag| world.get::<CsqcFields>(tag))
        else {
            break;
        };
        transform = own_transform(world, storage, tag_fields) * transform;
        view_model |= tag_fields.float(hot.renderflags) as i32 & rf::VIEWMODEL != 0;
        tag = tag_fields.entity(tag_slot, root);
    }

    Some(SceneEntity {
        model,
        transform,
        frame: fields.float(hot.frame) as u8,
        skin: fields.float(hot.skin) as u8,
        view_model,
    })
}

/// `addentity`: adds `entity` to the scene as it is now.
pub fn add_entity(world: &mut World, root: Entity, entity: Entity) -> Result<(), InteropError> {
    if entity == root {
        warn!("addentity: can't add world");
        return Ok(());
    }
    let storage = csqc_storage(world, root).ok_or_else(|| qc_error("CSQC isn't loaded"))?;
    if let Some(snapshot) = snapshot(world, root, &storage, entity)
        && let Some(mut scene) = world.get_resource_mut::<CsqcScene>()
    {
        scene.entities.push(snapshot);
    }
    Ok(())
}

/// `addentities`: adds each entity whose `drawmask` has a bit of `mask` to the scene, after
/// calling its `predraw` (which can stop it being added by returning true), like FTEQW's
/// `PF_R_AddEntityMask`.
pub fn add_entities(world: &mut World, root: Entity, mask: i32) -> Result<(), InteropError> {
    let storage = csqc_storage(world, root).ok_or_else(|| qc_error("CSQC isn't loaded"))?;
    let vm = world.get::<QcVm>(root).ok_or_else(|| qc_error("CSQC isn't loaded"))?.0.clone();
    let hot = storage.hot().clone();
    let entities = world
        .get::<CsqcEdicts>(root)
        .map(|edicts| edicts.iter().collect::<Vec<_>>())
        .unwrap_or_default();

    let old_self = storage.get_global(world, "self")?;
    let mut result = Ok(());
    for entity in entities {
        let Some(fields) = world.get::<CsqcFields>(entity) else {
            continue;
        };
        if entity == root || fields.float(hot.drawmask) as i32 & mask == 0 {
            continue;
        }
        if let Some(predraw) = fields.function(hot.predraw) {
            storage.set_global(world, "self", QcValue::Entity(entity))?;
            match vm.call_with_world::<f32>(
                world,
                predraw.0,
                Vec::<bevy_mod_scripting_qcvm::qcvm::Value>::new(),
            ) {
                // Removed by its `predraw`, or it asked not to be drawn.
                Ok(skip) if skip != 0. || world.get::<CsqcFields>(entity).is_none() => continue,
                Ok(_) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if let Some(snapshot) = snapshot(world, root, &storage, entity)
            && let Some(mut scene) = world.get_resource_mut::<CsqcScene>()
        {
            scene.entities.push(snapshot);
        }
    }
    storage.set_global(world, "self", old_self)?;

    if let Some(mut scene) = world.get_resource_mut::<CsqcScene>() {
        scene.engine_entities |= mask & mask::ENGINE != 0;
        scene.view_model |= mask & mask::VIEWMODEL != 0;
    }
    result
}

/// `makestatic`: draws `entity` as it is now every frame from now on, and removes it.
pub fn make_static(world: &mut World, root: Entity, entity: Entity) -> Result<(), InteropError> {
    let storage = csqc_storage(world, root).ok_or_else(|| qc_error("CSQC isn't loaded"))?;
    if let Some(snapshot) = snapshot(world, root, &storage, entity) {
        world.get_resource_or_init::<CsqcStatics>().0.push(snapshot);
    }
    storage.free(world, entity)
}

/// The rotation from Quake's view axes (x forward, y left, z up) to a camera's (looking down -z,
/// with y up).
fn view_axes() -> Mat4 {
    Mat4::from_cols(Vec4::NEG_Z, Vec4::NEG_X, Vec4::Y, Vec4::W)
}

/// Shows the scene's entities (and the static ones) with [`CsqcRenderPool`], hiding the pooled
/// entities that aren't needed this frame.
#[expect(clippy::type_complexity)]
pub fn render_csqc_entities(
    mut commands: Commands,
    csqc: Option<Res<Csqc>>,
    scene: Res<CsqcScene>,
    statics: Option<Res<CsqcStatics>>,
    mut pool: ResMut<CsqcRenderPool>,
    mut pooled: Query<
        (
            &mut Transform,
            &mut Visibility,
            &mut RenderLayers,
            Option<&WorldAssetRoot>,
            Option<&mut MdlSettings>,
        ),
        With<CsqcRenderEntity>,
    >,
    overlay_cameras: Query<
        (&GlobalTransform, &RenderLayers),
        (With<Camera3d>, Without<CsqcRenderEntity>),
    >,
) {
    let full = csqc.is_some_and(|csqc| csqc.mode == CsqcMode::Full);
    let visible = full && scene.rendered_this_frame && scene.view.draw_world;
    let statics = statics.as_ref().map(|s| s.0.as_slice()).unwrap_or_default();
    let entities: &[SceneEntity] = if visible { &scene.entities } else { &[] };
    let statics: &[SceneEntity] = if visible { statics } else { &[] };

    let overlay = RenderLayers::layer(OVERLAY_RENDER_LAYER);
    let overlay_camera = overlay_cameras
        .iter()
        .find(|(_, layers)| layers.intersects(&overlay))
        .map(|(transform, _)| transform.to_matrix() * view_axes());

    let mut used = 0;
    for entity in entities.iter().chain(statics) {
        let (transform, layers) = match (entity.view_model, overlay_camera) {
            (true, Some(camera)) => {
                (Transform::from_matrix(camera * entity.transform.to_matrix()), overlay.clone())
            }
            // There's no overlay camera to draw the view model with.
            (true, None) => continue,
            (false, _) => (entity.transform, RenderLayers::default()),
        };

        // Respawn pooled entities that something else despawned (e.g. with their parent).
        while pool.0.get(used).is_some_and(|&e| !pooled.contains(e)) {
            pool.0.remove(used);
        }
        let Some(&pooled_entity) = pool.0.get(used) else {
            let new = commands
                .spawn((
                    Name::new("CSQC entity"),
                    CsqcRenderEntity,
                    transform,
                    Visibility::Inherited,
                    layers,
                    WorldAssetRoot(entity.model.clone()),
                    MdlSettings { frame: entity.frame, skin: entity.skin },
                ))
                .id();
            pool.0.push(new);
            used += 1;
            continue;
        };
        used += 1;

        let Ok((mut old_transform, mut visibility, mut old_layers, root, settings)) =
            pooled.get_mut(pooled_entity)
        else {
            continue;
        };
        if *old_transform != transform {
            *old_transform = transform;
        }
        if *visibility != Visibility::Inherited {
            *visibility = Visibility::Inherited;
        }
        if *old_layers != layers {
            *old_layers = layers;
        }
        if root.map(|root| &root.0) != Some(&entity.model) {
            commands.entity(pooled_entity).insert(WorldAssetRoot(entity.model.clone()));
        }
        let new_settings = MdlSettings { frame: entity.frame, skin: entity.skin };
        match settings {
            Some(mut settings) => {
                if settings.frame != new_settings.frame {
                    settings.frame = new_settings.frame;
                }
                if settings.skin != new_settings.skin {
                    settings.skin = new_settings.skin;
                }
            }
            None => {
                commands.entity(pooled_entity).insert(new_settings);
            }
        }
    }

    for &unused in pool.0.iter().skip(used) {
        if let Ok((_, mut visibility, ..)) = pooled.get_mut(unused)
            && *visibility != Visibility::Hidden
        {
            *visibility = Visibility::Hidden;
        }
    }
}

/// Hides the engine's entities while full CSQC is drawing the scene without them (it didn't call
/// `addentities(MASK_ENGINE)`), and shows them again otherwise.
pub fn hide_engine_entities(
    csqc: Option<Res<Csqc>>,
    scene: Res<CsqcScene>,
    conn: Option<Res<Connection>>,
    mut commands: Commands,
    mut visibilities: Query<&mut Visibility, Without<CsqcHiddenEngineEntity>>,
    mut hidden: Query<(Entity, &mut Visibility), With<CsqcHiddenEngineEntity>>,
) {
    let full = csqc.is_some_and(|csqc| csqc.mode == CsqcMode::Full);
    if full && !scene.engine_entities {
        let Some(state) = conn.as_ref().and_then(|conn| conn.client_state()) else {
            return;
        };
        for &entity in state.server_entity_to_client_entity.values() {
            if let Ok(mut visibility) = visibilities.get_mut(entity)
                && *visibility != Visibility::Hidden
            {
                *visibility = Visibility::Hidden;
                commands.entity(entity).insert(CsqcHiddenEngineEntity);
            }
        }
    } else {
        for (entity, mut visibility) in &mut hidden {
            *visibility = Visibility::Inherited;
            commands.entity(entity).remove::<CsqcHiddenEngineEntity>();
        }
    }
}

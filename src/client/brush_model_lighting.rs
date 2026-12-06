//! Lights brush models from their own BSP files (e.g. ammo and health boxes) with the
//! map's light grid, like MDLs. Doesn't affect BSP models like doors/platforms/etc.

use bevy::{
    ecs::entity_disabling::Disabled, light::LightProbe, pbr::Lightmap, prelude::*,
    world_serialization::WorldAssetRoot,
};
use bevy_mod_mdl::MdlFlatLighting;
use seismon_bsp::{bsp::lighting::AnimatedLightingHandle, geometry::BrushGeometry};

use super::{Connection, ServerMessageSystems, state::Worldspawn};

pub(crate) struct BrushModelLightingPlugin;

impl Plugin for BrushModelLightingPlugin {
    fn build(&self, app: &mut App) {
        // In `Update` so that the meshes are re-specialized in this frame's `PostUpdate`.
        app.add_systems(
            Update,
            (mark_item_brush_models, mark_item_lighting, apply_item_lighting)
                .chain()
                .after(ServerMessageSystems),
        );
    }
}

/// An entity whose model is a BSP file of its own (an item), rather than part of the map.
#[derive(Component, Debug, Default)]
pub struct ItemBrushModel;

/// A mesh of an [`ItemBrushModel`], holding the lightmap baked into its BSP (if any) so that it
/// can be put back when models stop being lit by the map's light grid.
#[derive(Component, Clone)]
pub struct ItemBrushMesh {
    lightmap: Option<(Lightmap, AnimatedLightingHandle)>,
}

/// A light probe (light grid) from an [`ItemBrushModel`]'s own BSP.
#[derive(Component, Debug, Default)]
pub struct ItemLightProbe;

/// Marks entities whose model is a BSP other than the map's as [`ItemBrushModel`]s.
fn mark_item_brush_models(
    mut commands: Commands,
    conn: Option<Res<Connection>>,
    worldspawns: Query<&Worldspawn>,
    models: Query<(Entity, &WorldAssetRoot, Has<ItemBrushModel>)>,
) {
    let Some(map_path) = conn
        .as_ref()
        .and_then(|conn| conn.client_state.as_ref())
        .and_then(|state| worldspawns.get(state.worldspawn).ok())
        .and_then(|worldspawn| worldspawn.bsp.path())
    else {
        return;
    };

    for (entity, model, marked) in &models {
        let is_item = model.0.path().is_some_and(|path| {
            path.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bsp"))
                && path.path() != map_path.path()
        });

        // An entity's model can change, e.g. when an item is picked up.
        match (is_item, marked) {
            (true, false) => {
                commands.entity(entity).insert(ItemBrushModel);
            }
            (false, true) => {
                commands.entity(entity).remove::<ItemBrushModel>();
            }
            _ => {}
        }
    }
}

/// Marks the meshes and light probes in [`ItemBrushModel`]s' models, keeping their baked lighting.
#[expect(clippy::type_complexity, reason = "Bevy queries")]
fn mark_item_lighting(
    mut commands: Commands,
    items: Query<Entity, With<ItemBrushModel>>,
    children: Query<&Children>,
    meshes: Query<
        (Option<&Lightmap>, Option<&AnimatedLightingHandle>),
        (With<BrushGeometry>, Without<ItemBrushMesh>),
    >,
    probes: Query<(), (With<LightProbe>, Without<ItemLightProbe>)>,
) {
    for item in &items {
        for descendant in children.iter_descendants(item) {
            if let Ok((lightmap, animated)) = meshes.get(descendant) {
                let lightmap = lightmap.cloned().zip(animated.cloned());
                commands.entity(descendant).insert(ItemBrushMesh { lightmap });
            } else if probes.contains(descendant) {
                commands.entity(descendant).insert(ItemLightProbe);
            }
        }
    }
}

/// Removes or restores the baked lighting of items, following [`MdlFlatLighting`].
#[expect(clippy::type_complexity, reason = "Bevy queries")]
fn apply_item_lighting(
    mut commands: Commands,
    flat: Res<MdlFlatLighting>,
    mut lightmapped: Query<(Entity, &mut Mesh3d), (With<ItemBrushMesh>, With<Lightmap>)>,
    mut unlightmapped: Query<(Entity, &ItemBrushMesh, &mut Mesh3d), Without<Lightmap>>,
    enabled_probes: Query<Entity, With<ItemLightProbe>>,
    disabled_probes: Query<Entity, (With<ItemLightProbe>, With<Disabled>)>,
) {
    // Whether a mesh is lightmapped is part of its pipeline, but Bevy only re-specializes meshes
    // whose mesh or material changed, so `Mesh3d` is marked as changed.
    if flat.enabled {
        for (entity, baked, mut mesh) in &mut unlightmapped {
            if let Some(lightmap) = &baked.lightmap {
                mesh.set_changed();
                commands.entity(entity).insert(lightmap.clone());
            }
        }
        for probe in &disabled_probes {
            commands.entity(probe).remove::<Disabled>();
        }
    } else {
        for (entity, mut mesh) in &mut lightmapped {
            mesh.set_changed();
            // `seismon_bsp` puts the lightmap back on meshes with an `AnimatedLightingHandle`.
            commands.entity(entity).remove::<(Lightmap, AnimatedLightingHandle)>();
        }
        // Queries only match disabled entities if they ask for `Disabled`, so these are the
        // enabled ones.
        for probe in &enabled_probes {
            commands.entity(probe).insert(Disabled);
        }
    }
}

//! Works around stale model instances when an entity's model changes before its old model loads.
//!
//! When [`WorldAssetRoot`] changes, Bevy despawns the entity's previous [`WorldInstance`], but
//! only if it has already been spawned. If the previous model hadn't finished loading yet, its
//! queued spawn survives and is later spawned under the entity alongside the new model. Entities
//! that change model in their first frames (e.g. Arcane Dimensions' delayed-spawn monsters and
//! effects) then draw both models, and receive frame and skin settings meant for the new one.
//!
//! [`WorldAssetRoot`]: bevy::world_serialization::WorldAssetRoot

use bevy::{
    prelude::*,
    world_serialization::{WorldInstance, WorldInstanceReady, WorldInstanceSpawner},
};

pub(crate) struct ModelInstancePlugin;

impl Plugin for ModelInstancePlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(despawn_stale_instances);
    }
}

/// Despawns an instance that finished spawning after its entity had moved on to another model.
fn despawn_stale_instances(
    ready: On<WorldInstanceReady>,
    instances: Query<&WorldInstance>,
    mut spawner: ResMut<WorldInstanceSpawner>,
) {
    if let Ok(current) = instances.get(ready.entity)
        && **current != ready.instance_id
    {
        spawner.despawn_instance(ready.instance_id);
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        world_serialization::{WorldAsset, WorldAssetRoot, WorldSerializationPlugin},
    };

    use super::*;

    #[derive(Component, Reflect)]
    #[reflect(Component)]
    struct Model(u32);

    fn model(id: u32) -> WorldAsset {
        let mut world = World::new();
        world.spawn(Model(id));
        WorldAsset::new(world)
    }

    fn models(app: &mut App, parent: Entity) -> Vec<u32> {
        let mut query = app.world_mut().query::<(&Model, &ChildOf)>();
        query
            .iter(app.world())
            .filter(|(_, child_of)| child_of.parent() == parent)
            .map(|(model, _)| model.0)
            .collect()
    }

    #[test]
    fn model_changed_before_load_is_not_spawned() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            WorldSerializationPlugin,
            ModelInstancePlugin,
        ))
        .register_type::<Model>();

        // Reserve handles for two models that haven't loaded yet.
        let (old, new) = {
            let assets = app.world().resource::<Assets<WorldAsset>>();
            (assets.reserve_handle(), assets.reserve_handle())
        };

        let entity = app.world_mut().spawn(WorldAssetRoot(old.clone())).id();
        app.update();
        app.world_mut().entity_mut(entity).insert(WorldAssetRoot(new.clone()));
        app.update();

        // Both models finish loading.
        let mut assets = app.world_mut().resource_mut::<Assets<WorldAsset>>();
        assets.insert(old.id(), model(0)).unwrap();
        assets.insert(new.id(), model(1)).unwrap();
        for _ in 0..3 {
            app.update();
        }

        assert_eq!(models(&mut app, entity), [1]);
    }
}

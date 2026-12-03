use std::io;

use bevy::{
    asset::{AssetLoader, AsyncReadExt},
    platform::collections::hash_map::Entry,
    tasks::ConditionalSendFuture,
};
use bevy_mesh::MeshCompressionArgs;
use brush::{BrushSurfacePolygon, ConvexHull, generate_mesh_from_brush_polygons};
use config::TextureLoadView;
use geometry::{Brushes, BrushesAsset, MapGeometryTexture};

use crate::{
    class::{
        QuakeClassMeshView, QuakeClassSpawnView, generate_class_map, spawn_quake_entity_into_scene,
    },
    geometry::BrushGeometry,
    util::{LoaderAssetServer, MapFileType, TextureSizeCache},
};

use super::*;

#[derive(TypePath)]
pub struct QuakeMapLoader {
    pub asset_server: LoaderAssetServer,
    pub tb_server: BspLoaderAssetServer,
    pub type_registry: AppTypeRegistry,
}
impl FromWorld for QuakeMapLoader {
    fn from_world(world: &mut World) -> Self {
        Self {
            asset_server: LoaderAssetServer::from_world(world),
            tb_server: world.resource::<BspLoaderAssetServer>().clone(),
            type_registry: world.resource::<AppTypeRegistry>().clone(),
        }
    }
}
impl QuakeMapLoader {
    /// The type registry cannot be read in an async context because the read lock doesn't implement Send. (Still not really sure why)
    /// And so, we have to use a non-async function to do this.
    pub fn generate_class_map(&self) -> HashMap<&'static str, &'static class::ErasedQuakeClass> {
        generate_class_map(&self.type_registry.read())
    }
}
impl AssetLoader for QuakeMapLoader {
    type Asset = QuakeMap;
    type Settings = ();
    type Error = anyhow::Error;

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        _settings: &Self::Settings,
        load_context: &mut bevy::asset::LoadContext,
    ) -> impl ConditionalSendFuture<Output = Result<Self::Asset, Self::Error>> {
        Box::pin(async move {
            let asset_server = self.asset_server.get()?;
            let mut input = String::new();
            reader.read_to_string(&mut input).await?;

            let quake_map = quake_map::parse(&mut io::Cursor::new(input))?;
            let mut entities = QuakeMapEntities::from_quake_map(quake_map);

            let mut mesh_handles = Vec::new();
            let mut brush_lists = HashMap::default();

            let mut world = World::new();

            // Handle origin brushes
            for map_entity in entities.iter_mut() {
                let origin_point = map_entity
                    .brushes
                    .iter()
                    .enumerate()
                    .find(|(_, brush)| {
                        brush.surfaces.iter().all(|surface| {
                            self.tb_server.config.origin_textures.contains(&surface.texture)
                        })
                    })
                    .map(|(brush_idx, brush)| {
                        (
                            brush_idx,
                            self.tb_server.config.from_bevy_space_f64(brush.center()).as_vec3(),
                        )
                    });

                if let Some((origin_brush_idx, origin_point)) = origin_point {
                    map_entity
                        .properties
                        .insert("origin".to_string(), origin_point.fgd_to_string_unquoted());
                    map_entity.brushes.remove(origin_brush_idx);
                }
            }

            let class_map = self.generate_class_map();

            let mut texture_size_cache: TextureSizeCache<&str> = default();
            let mut material_cache: HashMap<&str, Handle<GenericMaterial>> = default();

            for (map_entity_idx, map_entity) in entities.iter().enumerate() {
                let Some(classname) = map_entity.properties.get("classname") else { continue };
                let Some(class) = class_map.get(classname.as_str()).copied() else {
                    if !self.tb_server.config.suppress_invalid_entity_definitions {
                        error!(
                            "No class found for classname `{classname}` on entity {map_entity_idx}"
                        );
                    }

                    continue;
                };

                let entity = world.spawn_empty().id();

                let mut meshes = Vec::new();

                if class.info.ty.is_solid() {
                    let mut grouped_polygons: HashMap<&str, Vec<BrushSurfacePolygon>> = default();

                    for brush in &map_entity.brushes {
                        for polygon in brush.polygonize() {
                            grouped_polygons
                                .entry(&polygon.surface.texture)
                                .or_insert_with(|| Vec::with_capacity(8))
                                .push(polygon);
                        }
                    }

                    meshes.reserve(grouped_polygons.len());

                    for (texture, polygons) in grouped_polygons {
                        if self.tb_server.config.auto_remove_textures.contains(texture) {
                            continue;
                        }

                        let texture_size = texture_size_cache
                            .entry(texture, load_context, &self.tb_server.config)
                            .await;

                        // Unrolled into match expression because async
                        let material = match material_cache.entry(texture) {
                            Entry::Occupied(x) => x.into_mut(),
                            Entry::Vacant(x) => x.insert(
                                (self.tb_server.config.load_loose_texture)(TextureLoadView {
                                    name: texture,
                                    tb_server: &self.tb_server,
                                    load_context,
                                    asset_server: &asset_server,
                                    entities: &entities,
                                    #[cfg(feature = "client")]
                                    alpha_mode: None,
                                    #[cfg(feature = "bsp")]
                                    embedded_textures: None,
                                })
                                .await,
                            ),
                        }
                        .clone();

                        let mut mesh = generate_mesh_from_brush_polygons(
                            &polygons,
                            &self.tb_server.config,
                            texture_size,
                        );

                        if let Ok(origin_point) = map_entity.get::<Vec3>("origin") {
                            mesh = mesh.translated_by(-origin_point);
                        }

                        let mesh_entity = world
                            .spawn((Name::new(texture.to_string()), Transform::default()))
                            .id();

                        let mesh = mesh
                            .compressed_mesh(&MeshCompressionArgs::regular())
                            .unwrap_or_else(|(mesh, errs)| {
                                warn!("Could not compress map mesh: {errs:?}");
                                mesh
                            });

                        meshes.push((
                            mesh_entity,
                            mesh,
                            MapGeometryTexture {
                                name: Some(texture.to_owned()),
                                material,
                                #[cfg(all(feature = "client", feature = "bsp"))]
                                lightmap: None,
                                #[cfg(feature = "bsp")]
                                flags: BspTexFlags::Normal,
                            },
                        ));
                    }
                }

                let mut mesh_views = meshes
                    .iter_mut()
                    .map(|(entity, mesh, texture)| QuakeClassMeshView {
                        entity: *entity,
                        mesh,
                        texture,
                    })
                    .collect_vec();

                let mut view = QuakeClassSpawnView {
                    file_type: MapFileType::Map,
                    tb_config: &self.tb_server.config,
                    src_entity: map_entity,
                    src_entity_idx: map_entity_idx,
                    type_registry: &self.type_registry.read(),
                    class_map: &class_map,
                    class,
                    world: &mut world,
                    entity,
                    load_context,
                    meshes: &mut mesh_views,
                };

                spawn_quake_entity_into_scene(&mut view).map_err(|err| {
                    anyhow!("spawning entity {map_entity_idx} ({classname}): {err}")
                })?;

                for (mesh_entity, mesh, _) in meshes {
                    let handle =
                        load_context.add_labeled_asset(format!("Mesh{}", mesh_handles.len()), mesh);

                    // We add the children at the end to prevent the console flooding with warnings about broken Transform and Visibility hierarchies.
                    world.entity_mut(mesh_entity).insert((
                        Mesh3d(handle.clone()),
                        ChildOf(entity),
                        BrushGeometry,
                    ));

                    mesh_handles.push(handle);
                }

                // If we have brushes, add them as an asset and insert them
                if !map_entity.brushes.is_empty() {
                    let brush_list_handle = load_context.add_labeled_asset(
                        format!("Brushes{map_entity_idx}"),
                        BrushesAsset(map_entity.brushes.clone()),
                    );
                    brush_lists.insert(map_entity_idx, brush_list_handle.clone());

                    world.entity_mut(entity).insert(Brushes::Shared(brush_list_handle));
                }
                // HACK: Some solid entities (like TrenchBroom's linked groups) might not have any brushes in them. This removes an annoying warning printed in the console in this case.
                //       This could probably be better implemented if we had scene systems, but oh well.
                #[cfg(feature = "physics-integration")]
                if !world.entity(entity).contains::<Brushes>() {
                    world.entity_mut(entity).remove::<crate::physics::ConvexCollision>();
                }
            }

            drop(texture_size_cache);
            drop(material_cache);

            Ok(QuakeMap {
                scene: load_context.add_labeled_asset("Scene".to_string(), WorldAsset::new(world)),
                meshes: mesh_handles,
                brush_lists,
                entities,
            })
        })
    }

    fn extensions(&self) -> &[&str] {
        &["map"]
    }
}

#[cfg(test)]
mod tests {
    #[allow(unused)]
    use super::*;

    #[cfg(feature = "client")]
    fn test_app() -> App {
        let mut app = App::new();

        // Can't find a better solution than this mess :(
        #[rustfmt::skip]
		app
			.add_plugins((
				AssetPlugin::default(),
				TaskPoolPlugin::default(),
				bevy::time::TimePlugin,
			))
			.init_asset::<Image>()
			.init_asset::<StandardMaterial>()
			.add_plugins(
				CorePlugin(
					BspLoaderConfig::default()
						.suppress_invalid_entity_definitions(true)
				)
			)
			.init_asset::<Mesh>()
			.init_asset::<WorldAsset>()
			.init_asset::<QuakeMap>()
			.init_asset::<BrushesAsset>()
			.init_asset_loader::<QuakeMapLoader>()
		;
        app
    }

    #[cfg(feature = "client")]
    #[test]
    fn map_loading() {
        let app = test_app();

        smol::block_on(async {
            app.world()
                .resource::<AssetServer>()
                .load_builder()
                .load_untyped_async("maps/example.map")
                .await
                .unwrap();
        });
    }

    /// The [`AssetServer`] owns its loaders, so the loader must not keep the server alive in turn.
    #[cfg(feature = "client")]
    #[test]
    fn loader_drops_with_app() {
        let app = test_app();
        let loader = std::sync::Arc::downgrade(
            &smol::block_on(
                app.world().resource::<AssetServer>().get_asset_loader_with_extension("map"),
            )
            .unwrap(),
        );

        drop(app);
        assert!(loader.upgrade().is_none(), "the AssetServer outlived its App");
    }
}

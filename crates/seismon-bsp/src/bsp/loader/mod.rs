#[cfg(feature = "client")]
mod irradiance_volume;
#[cfg(feature = "client")]
mod lightmap;
mod models;
mod textures;

use std::io;

use bevy::{
    asset::{AssetLoader, LoadContext},
    tasks::ConditionalSendFuture,
};
use bsp::*;
#[cfg(feature = "client")]
use irradiance_volume::load_irradiance_volumes;
#[cfg(feature = "client")]
use lightmap::BspLightmap;
use models::{compute_models, finalize_models};
use qmap::QuakeMapEntities;
use textures::EmbeddedTextures;

#[cfg(feature = "client")]
use crate::bsp::lighting::AnimatedLightingHandle;
use crate::{
    geometry::{AlternateTexture, BrushGeometry, Brushes, LocalSpaceBrushes},
    *,
};

pub(crate) struct BspLoadCtx<'a, 'lc: 'a> {
    pub loader: &'a BspLoader,
    pub load_context: &'a mut LoadContext<'lc>,
    pub asset_server: &'a AssetServer,
    pub data: &'a BspData,
    pub entities: &'a QuakeMapEntities,
}

#[derive(TypePath)]
pub struct BspLoader {
    pub tb_server: BspLoaderAssetServer,
    pub asset_server: crate::util::LoaderAssetServer,
}
impl FromWorld for BspLoader {
    fn from_world(world: &mut World) -> Self {
        Self {
            tb_server: world.resource::<BspLoaderAssetServer>().clone(),
            asset_server: crate::util::LoaderAssetServer::from_world(world),
        }
    }
}

impl AssetLoader for BspLoader {
    type Asset = Bsp;
    type Error = anyhow::Error;
    type Settings = ();

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        _settings: &Self::Settings,
        load_context: &mut LoadContext,
    ) -> impl ConditionalSendFuture<Output = Result<Self::Asset, Self::Error>> {
        Box::pin(async move {
            let asset_server = self.asset_server.get()?;
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await?;

            let lit = load_context
                .read_asset_bytes(load_context.path().path().with_extension("lit"))
                .await
                .ok();

            let data = BspData::parse(BspParseInput {
                bsp: &bytes,
                lit: lit.as_deref(),
                settings: self.tb_server.config.bsp_parse_settings.clone(),
            })?;

            let fixed_entities_lump =
                qbsp::util::quake_string_to_utf8(&data.entities, "\\<b>", "\\</b>");

            let quake_map = quake_map::parse(&mut io::Cursor::new(fixed_entities_lump))
                .map_err(|err| anyhow!("Parsing entities: {err}"))?;
            let entities = QuakeMapEntities::from_quake_map(quake_map);

            let mut ctx = BspLoadCtx {
                loader: self,
                load_context,
                asset_server: &asset_server,
                data: &data,
                entities: &entities,
            };

            let embedded_textures = EmbeddedTextures::setup(&mut ctx).await?;

            #[cfg(feature = "client")]
            let lightmap = BspLightmap::compute(&mut ctx)?;
            #[cfg(not(feature = "client"))]
            let lightmap = None;

            let models = compute_models(&mut ctx, &lightmap, &embedded_textures).await;
            let embedded_textures = embedded_textures.finalize(&mut ctx);

            let bsp_models = finalize_models(&mut ctx, models)?;

            // Inserted directly on each mesh entity rather than waiting for `BspLightingPlugin::insert_animated_lightmaps`,
            // so that the `Lightmap` is present before Bevy first specializes the mesh's pipeline.
            // Bevy doesn't re-specialize on `Changed<Lightmap>`, so a late insert can leave the mesh unlit.
            #[cfg(feature = "client")]
            let lightmap_component = lightmap.as_ref().map(|lm| bevy::pbr::Lightmap {
                image: lm.output.clone(),
                uv_rect: Rect::new(0., 0., 1., 1.),
                bicubic_sampling: self.tb_server.config.bicubic_lightmap_filtering,
            });

            #[cfg(feature = "client")]
            let mut irradiance_volumes = Vec::new();

            let mut models = Vec::with_capacity(bsp_models.len());

            for (model_idx, model) in bsp_models.iter().enumerate() {
                let mut world = World::new();

                // Root entity of the model, parent of all of its meshes. Brushes are stored here for physics.
                let mut root =
                    world.spawn((Name::new(format!("Model{model_idx}")), Transform::default()));
                #[cfg(feature = "client")]
                root.insert(Visibility::default());

                match &model.brushes {
                    Some(GenericBrushListHandle::Hulls(handle)) => {
                        root.insert((Brushes::Bsp(handle.clone()), LocalSpaceBrushes));
                    }
                    Some(GenericBrushListHandle::Brushes(handle)) => {
                        root.insert((Brushes::Shared(handle.clone()), LocalSpaceBrushes));
                    }
                    None => {}
                }

                let root = root.id();

                for BspMesh {
                    name,
                    mesh,
                    material,
                    alternate_material,
                    #[cfg(feature = "client")]
                    lightmap,
                } in model.meshes.iter()
                {
                    if self.tb_server.config.auto_remove_textures.contains(name) {
                        continue;
                    }

                    let mut mesh_entity = world.spawn((
                        Name::new(name.clone()),
                        Transform::default(),
                        Mesh3d(mesh.clone()),
                        GenericMaterial3d(material.clone()),
                        BrushGeometry,
                        ChildOf(root),
                    ));
                    #[cfg(feature = "client")]
                    mesh_entity.insert(Visibility::default());

                    if let Some(alternate) = alternate_material {
                        mesh_entity.insert(AlternateTexture {
                            primary: material.clone(),
                            alternate: alternate.clone(),
                        });
                    }

                    #[cfg(feature = "client")]
                    if let Some(lightmap) = lightmap {
                        mesh_entity.insert(AnimatedLightingHandle(lightmap.clone()));

                        if let Some(lightmap_component) = &lightmap_component {
                            mesh_entity.insert(lightmap_component.clone());
                        }
                    }
                }

                // Light grids are map-global, so they belong to worldspawn.
                #[cfg(feature = "client")]
                if model_idx == 0 {
                    irradiance_volumes = load_irradiance_volumes(&mut ctx, &mut world, root);
                }

                models.push(
                    ctx.load_context
                        .add_labeled_asset(format!("Model{model_idx}"), WorldAsset::new(world)),
                );
            }

            let trenchbroom_to_bevy_scale = self.tb_server.config.scale.recip();
            let trenchbroom_to_bevy_mat3 = trenchbroom_to_bevy_scale
                * Mat3 { x_axis: Vec3::NEG_Y, y_axis: Vec3::Z, z_axis: Vec3::NEG_X }.transpose();

            Ok(Bsp {
                embedded_textures,
                #[cfg(feature = "client")]
                lightmap: lightmap.map(|lm| lm.animated_lighting),
                #[cfg(feature = "client")]
                irradiance_volumes,
                raw_models: bsp_models,
                models,

                data: Arc::new(data),
                entities,
                transform: Transform::from_matrix(Mat4::from_mat3(trenchbroom_to_bevy_mat3)),
            })
        })
    }

    fn extensions(&self) -> &[&str] {
        &["bsp"]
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
				MaterializePlugin::new(TomlMaterialDeserializer),
				ImagePlugin::default(),
			))
			.init_asset::<Image>()
			.init_asset::<StandardMaterial>()
			.add_plugins(
				CorePlugin(
					BspLoaderConfig::default()
						.suppress_invalid_entity_definitions(true)
				)
			)
			.init_asset::<AnimatedLighting>()
			.init_asset::<Mesh>()
			.init_asset::<BrushHullsAsset>()
			.init_asset::<BrushesAsset>()
			.init_asset::<WorldAsset>()
			.init_asset::<Bsp>()
			.init_asset_loader::<BspLoader>()
		;
        app
    }

    /// Loads a BSP, and updates `app` so that it's added to [`Assets<Bsp>`].
    #[cfg(feature = "client")]
    fn load_bsp(app: &mut App, path: &str) -> Handle<Bsp> {
        let handle = smol::block_on(async {
            app.world()
                .resource::<AssetServer>()
                .load_builder()
                .load_untyped_async(path.to_string())
                .await
                .unwrap_or_else(|err| panic!("Loading {path}: {err}"))
                .try_typed::<Bsp>()
                .unwrap()
        });
        app.update();
        handle
    }

    #[cfg(feature = "client")]
    #[test]
    fn bsp_loading() {
        let mut app = test_app();
        load_bsp(&mut app, "maps/example.bsp");
    }

    /// Loads every BSP format we have test maps for (BSP2, BSP29 and Q2 BSP38) with irradiance volumes enabled,
    /// checking that one irradiance volume is loaded per light grid.
    #[cfg(feature = "client")]
    #[test]
    fn bsp_formats_and_irradiance_volumes() {
        let mut app = test_app();

        for path in [
            "maps/example.bsp",
            "maps/example_q1.bsp",
            "maps/librequake/lq_e0m1.bsp",
            "maps/librequake/lq_e0m1-quake2.bsp",
            "maps/librequake/lq_e0m2.bsp",
            "maps/librequake/lq_e0m2-quake2.bsp",
            "maps/librequake/lq_e0m3.bsp",
            "maps/librequake/lq_e0m3-quake2.bsp",
            "maps/librequake/lq_e0m4.bsp",
            "maps/librequake/lq_e0m4-quake2.bsp",
        ] {
            let handle = load_bsp(&mut app, path);
            let bsps = app.world().resource::<Assets<Bsp>>();
            let bsp = bsps.get(&handle).unwrap();

            let expected_volumes =
                match (&bsp.data.bspx.light_grids, &bsp.data.bspx.light_grid_octree) {
                    (Some(light_grids), _) => light_grids.len(),
                    (None, Some(_)) => 1,
                    (None, None) => 0,
                };

            println!(
                "{path}: {} models, LIGHTGRIDS sizes: {:?}, LIGHTGRID_OCTREE size: {:?}, irradiance volumes: {}",
                bsp.models.len(),
                bsp.data
                    .bspx
                    .light_grids
                    .as_ref()
                    .map(|grids| grids.iter().map(|grid| grid.size).collect::<Vec<_>>()),
                bsp.data.bspx.light_grid_octree.as_ref().map(|grid| grid.size),
                bsp.irradiance_volumes.len(),
            );
            assert_eq!(bsp.irradiance_volumes.len(), expected_volumes, "{path}");
        }
    }
}

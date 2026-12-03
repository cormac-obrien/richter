use super::*;
use crate::{
    brush::{Brush, BrushPlane, BrushSurface, BrushUV},
    *,
};
use bevy_mesh::{Indices, MeshCompressionArgs, PrimitiveTopology};
use bsp::*;
use qbsp::data::{BspLeaf, BspNodeRef, ModelBrushes};
use special_textures::AnimatedTextureName;

#[derive(Default)]
pub struct InternalModel {
    pub meshes: Vec<InternalModelMesh>,
}

// We need to run spawners before adding model assets because they have mutable access to meshes
pub struct InternalModelMesh {
    pub texture: MapGeometryTexture,
    pub alternate_material: Option<Handle<GenericMaterial>>,
    pub mesh: Mesh,
}

#[cfg(feature = "client")]
type Lightmap = BspLightmap;
#[cfg(not(feature = "client"))]
type Lightmap = LightmapUvMap;

pub async fn compute_models<'a, 'lc: 'a>(
    ctx: &mut BspLoadCtx<'a, 'lc>,
    lightmap: &Option<Lightmap>,
    embedded_textures: &EmbeddedTextures,
) -> Vec<InternalModel> {
    let tb_server = &ctx.loader.tb_server;
    let config = &tb_server.config;
    #[cfg(feature = "client")]
    let lightmap_uvs = lightmap.as_ref().map(|lm| &lm.uv_map);
    #[cfg(not(feature = "client"))]
    let lightmap_uvs = lightmap.as_ref();

    let mut models = Vec::with_capacity(ctx.data.models.len());

    for model_idx in 0..ctx.data.models.len() {
        let model_output = ctx.data.mesh_model(model_idx, lightmap_uvs);
        let mut model = InternalModel::default();
        model.meshes.reserve(model_output.meshes.len());

        for exported_mesh in model_output.meshes {
            let mut mesh =
                Mesh::new(PrimitiveTopology::TriangleList, config.brush_mesh_asset_usages);

            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, exported_mesh.positions);
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, exported_mesh.normals);
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_UV_0,
                exported_mesh.uvs.iter().map(qbsp::glam::Vec2::to_array).collect_vec(),
            );
            if let Some(lightmap_uvs) = &exported_mesh.lightmap_uvs {
                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_UV_1,
                    lightmap_uvs.iter().map(qbsp::glam::Vec2::to_array).collect_vec(),
                );
            }
            mesh.insert_indices(Indices::U32(exported_mesh.indices.into_flattened()));

            #[cfg(feature = "client")]
            if let Err(err) = mesh.generate_tangents() {
                error!(
                    "Failed to generate tangents for model {model_idx}, mesh with texture {}: {err}",
                    exported_mesh.texture.as_ref().map(|s| s.as_str()).unwrap_or("{unknown}")
                );
            }

            let texture_name = exported_mesh.texture.as_ref().map(|s| s.as_str());

            let material = match exported_mesh
                .texture
                .as_ref()
                .and_then(|tex| embedded_textures.textures.get(tex.as_str()))
            {
                Some(embedded_texture) => embedded_texture.material.clone(),
                None => {
                    (config.load_loose_texture)(TextureLoadView {
                        name: texture_name.unwrap_or(""),
                        tb_server,
                        load_context: ctx.load_context,
                        asset_server: ctx.asset_server,
                        entities: ctx.entities,
                        #[cfg(feature = "client")]
                        alpha_mode: None,
                        embedded_textures: Some(&embedded_textures.images),
                    })
                    .await
                }
            };

            let alternate_material = texture_name
                .and_then(AnimatedTextureName::parse)
                .and_then(|name| {
                    name.alternate_names()
                        .find_map(|alt| embedded_textures.textures.get(alt.as_str()))
                })
                .map(|alt| alt.material.clone());

            let mesh = mesh.compressed_mesh(&MeshCompressionArgs::regular()).unwrap_or_else(
                |(mesh, errs)| {
                    warn!("Could not compress map mesh: {errs:?}");
                    mesh
                },
            );

            model.meshes.push(InternalModelMesh {
                alternate_material,
                texture: MapGeometryTexture {
                    material,
                    #[cfg(feature = "client")]
                    lightmap: lightmap.as_ref().map(|lm| lm.animated_lighting.clone()),
                    name: texture_name.map(|s| s.to_string()),
                    flags: exported_mesh.tex_flags,
                },
                mesh,
            });
        }

        models.push(model)
    }

    models
}

/// Converts the brushes of a model in the `BRUSHLIST` BSPX lump into [`BrushHull`]s.
///
/// Output is in TrenchBroom/Quake space, the same space as the model's meshes.
fn model_brushes_to_brush_hull(model_brushes: &ModelBrushes) -> Vec<BrushHull> {
    model_brushes
        .brushes
        .iter()
        .map(|model_brush| {
            let min = model_brush.bound.min.as_dvec3();
            let max = model_brush.bound.max.as_dvec3();
            // `BrushPlane`s are `normal · point + distance = 0` with outward normals,
            // so the face at `max` along an axis with normal `+axis` has `distance = -max`.
            let (min, max) = ((-min).min(-max), (-min).max(-max));
            debug_assert!(min.x < max.x);
            debug_assert!(min.y < max.y);
            debug_assert!(min.z < max.z);

            let mut brush = BrushHull::default();
            brush.planes.reserve(6 + model_brush.planes.len());

            #[rustfmt::skip]
			brush.planes.extend([
				BrushPlane { normal: DVec3::Y,     distance:  min.y },
				BrushPlane { normal: DVec3::NEG_Y, distance: -max.y },
				BrushPlane { normal: DVec3::X,     distance:  min.x },
				BrushPlane { normal: DVec3::NEG_X, distance: -max.x },
				BrushPlane { normal: DVec3::Z,     distance:  min.z },
				BrushPlane { normal: DVec3::NEG_Z, distance: -max.z },
			]);

            brush.planes.extend(model_brush.planes.iter().map(|plane| BrushPlane {
                normal: plane.normal.as_dvec3(),
                distance: -plane.dist as f64,
            }));

            brush
        })
        .collect()
}

fn for_each_leaf(data: &BspData, node_ref: BspNodeRef, f: &mut impl FnMut(&BspLeaf)) {
    match node_ref {
        BspNodeRef::Node(idx) => {
            let node = &data.nodes[idx as usize];
            for_each_leaf(data, *node.front, f);
            for_each_leaf(data, *node.back, f);
        }
        BspNodeRef::Leaf(idx) => {
            f(&data.leaves[idx as usize]);
        }
    }
}

/// Computes the brushes of a model, either from the `BRUSHLIST` BSPX lump, or from the BSP's native brushes (e.g. Quake 2 BSPs).
///
/// Output is in TrenchBroom/Quake space, the same space as the model's meshes.
fn compute_model_brushes(ctx: &mut BspLoadCtx, model_idx: usize) -> Option<GenericBrushListHandle> {
    match &ctx.data.bspx.brush_list {
        Some(brush_list) => brush_list
            .iter()
            .find(|model_brushes| model_brushes.model_idx as usize == model_idx)
            .map(|model_brushes| {
                GenericBrushListHandle::Hulls(ctx.load_context.add_labeled_asset(
                    format!("Model{model_idx}Brushes"),
                    BrushHullsAsset(model_brushes_to_brush_hull(model_brushes)),
                ))
            }),
        None => {
            let bsp_model = &ctx.data.models[model_idx];
            let mut brushes: Vec<Brush> = Vec::new();

            for_each_leaf(ctx.data, bsp_model.hulls.root, &mut |leaf| {
                let Some(leaf_brushes) = &leaf.leaf_brushes else { return };

                for leaf_brush_idx in leaf_brushes.idx.0..leaf_brushes.idx.0 + leaf_brushes.num.0 {
                    let bsp_brush = &ctx.data.brushes
                        [ctx.data.leaf_brushes[leaf_brush_idx as usize].0 as usize];
                    let mut brush = Brush::default();

                    for brush_side_idx in
                        bsp_brush.first_side..bsp_brush.first_side + bsp_brush.num_sides
                    {
                        let brush_side = &ctx.data.brush_sides[brush_side_idx as usize];
                        let plane = &ctx.data.planes[brush_side.plane_idx.0 as usize];
                        let tex_info = &ctx.data.tex_info[brush_side.tex_info_idx.0 as usize];

                        brush.surfaces.push(BrushSurface {
							plane: BrushPlane {
								normal: plane.normal.as_dvec3(),
								distance: -plane.dist as f64,
							},
							texture: ctx
								.data
								.get_texture_name(tex_info)
								.expect("We couldn't get the texture name here. If this isn't a corrupted BSP, report this!")
								.to_string(),
							uv: BrushUV {
								offset: vec2(tex_info.projection.u_offset, tex_info.projection.v_offset),
								rotation: 0.,
								scale: Vec2::ONE,
								axes: Some([tex_info.projection.u_axis.as_dvec3(), tex_info.projection.v_axis.as_dvec3()]),
							},
						});
                    }

                    brushes.push(brush);
                }
            });

            if brushes.is_empty() {
                None
            } else {
                Some(GenericBrushListHandle::Brushes(
                    ctx.load_context.add_labeled_asset(
                        format!("Model{model_idx}Brushes"),
                        BrushesAsset(brushes),
                    ),
                ))
            }
        }
    }
}

pub fn finalize_models(
    ctx: &mut BspLoadCtx,
    models: Vec<InternalModel>,
) -> anyhow::Result<Vec<BspModel>> {
    Ok(models
        .into_iter()
        .enumerate()
        .map(|(model_idx, model)| BspModel {
            meshes: model
                .meshes
                .into_iter()
                .enumerate()
                .map(|(mesh_idx, model_mesh)| {
                    let mesh_handle = ctx.load_context.add_labeled_asset(
                        format!("Model{model_idx}Mesh{mesh_idx}"),
                        model_mesh.mesh,
                    );

                    BspMesh {
                        name: model_mesh.texture.name.unwrap_or_default(),
                        material: model_mesh.texture.material.clone(),
                        alternate_material: model_mesh.alternate_material,
                        #[cfg(feature = "client")]
                        lightmap: model_mesh.texture.lightmap.clone(),
                        mesh: mesh_handle,
                    }
                })
                .collect(),

            brushes: compute_model_brushes(ctx, model_idx),
        })
        .collect())
}

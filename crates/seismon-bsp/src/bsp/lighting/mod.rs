mod types;
pub use types::*;

use bevy::{
    asset::{RenderAssetUsages, embedded_asset},
    image::ImageSampler,
    pbr::Lightmap,
    render::{
        Render, RenderApp, RenderSystems,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        globals::{GlobalsBuffer, GlobalsUniform},
        render_asset::{RenderAssetPlugin, RenderAssets},
        render_resource::{binding_types::*, *},
        renderer::{RenderContext, RenderDevice, RenderGraph, RenderQueue},
        texture::GpuImage,
    },
};

use crate::*;

/// Max animators passed to a shader, must match value in `composite_lightmaps.wesl`.
pub const MAX_ANIMATORS: usize = 255;
/// Max number of steps in a [`LightingAnimator`].
pub const MAX_LIGHTMAP_FRAMES: usize = 64;

const IRRADIANCE_VOLUME_WORKGROUP_SIZE: u32 = 4;
const LIGHTMAP_WORKGROUP_SIZE: u32 = 8;

/// The format used for the out channel in lighting animation. I've found that [`TextureFormat::Rgba8UnormSrgb`] and the like show noticeable banding on slower animations.
pub(crate) const ANIMATED_LIGHTING_OUTPUT_TEXTURE_FORMAT: TextureFormat =
    TextureFormat::Rgba32Float;
pub(crate) fn new_animated_lighting_output_image(
    extent: Extent3d,
    dimension: TextureDimension,
) -> Image {
    let mut image = Image::new_fill(
        extent,
        dimension,
        // Bright color -- easy to spot errors
        [0.0_f32, 1., 0., 1.].map(|f| f.to_ne_bytes()).as_flattened(),
        ANIMATED_LIGHTING_OUTPUT_TEXTURE_FORMAT,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.usage |= TextureUsages::STORAGE_BINDING;
    image.sampler = ImageSampler::linear();
    image
}

pub struct BspLightingPlugin;
impl Plugin for BspLightingPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "composite_lightmaps.wesl");
        embedded_asset!(app, "composite_irradiance_volumes.wesl");

        #[rustfmt::skip]
		app
			.add_plugins(RenderAssetPlugin::<AnimatedLighting>::default())

			.add_plugins(ExtractResourcePlugin::<LightingAnimators>::default())
			.init_resource::<LightingAnimators>()

			.init_asset::<AnimatedLighting>()

			.add_systems(PreUpdate, Self::insert_animated_lightmaps)
		;

        let render_app = app.sub_app_mut(RenderApp);

        render_app.init_resource::<AnimatedLightingBindGroups>();

        render_app.add_systems(
            Render,
            Self::prepare_animated_lighting_bind_groups.in_set(RenderSystems::PrepareBindGroups),
        );

        render_app.add_systems(
            RenderGraph,
            composite_animated_lighting.before(bevy::core_pipeline::schedule::camera_driver),
        );
    }

    fn finish(&self, app: &mut App) {
        app.sub_app_mut(RenderApp).init_resource::<AnimatedLightingPipeline>();
    }
}
impl BspLightingPlugin {
    /// Inserts [`Lightmap`] components into entities with [`AnimatedLighting`].
    ///
    /// BSP meshes already get their [`Lightmap`] at load time; this handles [`AnimatedLightingHandle`]s added afterwards.
    pub fn insert_animated_lightmaps(
        mut commands: Commands,
        mut query: Query<
            (Entity, &AnimatedLightingHandle, Option<&mut Mesh3d>),
            (Without<Lightmap>, Without<IrradianceVolume>),
        >,
        animated_lighting_assets: Res<Assets<AnimatedLighting>>,
        tb_server: Res<BspLoaderAssetServer>,
    ) {
        for (entity, animated_lightmap, mesh) in &mut query {
            let Some(animated_lighting) = animated_lighting_assets.get(&animated_lightmap.0) else {
                continue;
            };

            match animated_lighting.ty {
                AnimatedLightingType::Lightmap => {
                    commands.entity(entity).insert(Lightmap {
                        image: animated_lighting.output.clone(),
                        uv_rect: Rect::new(0., 0., 1., 1.),
                        bicubic_sampling: tb_server.config.bicubic_lightmap_filtering,
                    });

                    // Bevy only re-specializes a mesh's pipeline on `Mesh3d`/`MeshMaterial3d` changes, not `Changed<Lightmap>`.
                    // If the mesh was already specialized without a lightmap, it would stay unlit, so force re-specialization.
                    if let Some(mut mesh) = mesh {
                        mesh.set_changed();
                    }
                }
                AnimatedLightingType::IrradianceVolume => {
                    commands.entity(entity).insert(IrradianceVolume {
                        voxels: animated_lighting.output.clone(),
                        intensity: tb_server.config.default_irradiance_volume_intensity,
                        affects_lightmapped_meshes: false, // TODO: This might help with normals?
                    });
                }
            }
        }
    }

    fn prepare_animated_lighting_bind_groups(
        animated_lighting_assets: Res<RenderAssets<AnimatedLighting>>,
        mut bind_groups: ResMut<AnimatedLightingBindGroups>,
        gpu_images: Res<RenderAssets<GpuImage>>,
        render_device: Res<RenderDevice>,
        pipeline: Res<AnimatedLightingPipeline>,
        animators: Res<LightingAnimators>,
        render_queue: Res<RenderQueue>,
        globals: Res<GlobalsBuffer>,
    ) {
        bind_groups.globals = Some(render_device.create_bind_group(
            None,
            &pipeline.globals_bind_group_layout,
            &[BindGroupEntry { binding: 0, resource: globals.buffer.into_binding() }],
        ));

        if !animated_lighting_assets.is_changed() && !animators.is_changed() {
            return;
        }
        bind_groups.values.clear();

        let mut target_animators = [LightingAnimator::default(); MAX_ANIMATORS];
        for (style, animator) in &animators.values {
            target_animators[style.0 as usize] = *animator;
        }
        let mut target_animators_buffer = StorageBuffer::from(target_animators);
        target_animators_buffer.set_label(Some("animators"));
        target_animators_buffer.write_buffer(&render_device, &render_queue);

        for (id, animated_lighting) in animated_lighting_assets.iter() {
            match animated_lighting.ty {
                AnimatedLightingType::Lightmap => {
                    bind_groups.values.insert(
                        id,
                        render_device.create_bind_group(
                            None,
                            &pipeline.lightmap_bind_group_layout,
                            &BindGroupEntries::sequential((
                                &gpu_images.get(&animated_lighting.input[0]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[1]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[2]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[3]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.styles).unwrap().texture_view,
                                target_animators_buffer.into_binding(),
                                &gpu_images.get(&animated_lighting.output).unwrap().texture_view,
                            )),
                        ),
                    );
                }
                AnimatedLightingType::IrradianceVolume => {
                    bind_groups.values.insert(
                        id,
                        render_device.create_bind_group(
                            None,
                            &pipeline.irradiance_volume_bind_group_layout,
                            &BindGroupEntries::sequential((
                                &gpu_images.get(&animated_lighting.input[0]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[1]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[2]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.input[3]).unwrap().texture_view,
                                &gpu_images.get(&animated_lighting.styles).unwrap().texture_view,
                                target_animators_buffer.into_binding(),
                                &gpu_images.get(&animated_lighting.output).unwrap().texture_view,
                            )),
                        ),
                    );
                }
            }
        }
    }
}

#[derive(Resource, Default)]
pub struct AnimatedLightingBindGroups {
    pub values: HashMap<AssetId<AnimatedLighting>, BindGroup>,
    pub globals: Option<BindGroup>,
}

#[derive(Resource, ExtractResource, Clone)]
#[extract_app(RenderApp)]
pub struct AnimatedLightingPipeline {
    lightmap_bind_group_layout: BindGroupLayout,
    irradiance_volume_bind_group_layout: BindGroupLayout,
    // Globals (for time) is split into another bind group, so i don't have to update the main bind group every frame.
    // Does this help with performance? No idea, I don't even know how to profile it.
    globals_bind_group_layout: BindGroupLayout,
    lightmap_pipeline: CachedComputePipelineId,
    irradiance_volume_pipeline: CachedComputePipelineId,
}
impl FromWorld for AnimatedLightingPipeline {
    fn from_world(world: &mut World) -> Self {
        let render_device = world.resource::<RenderDevice>();

        let lightmap_bind_group_layout = BindGroupLayoutDescriptor::new(
            "LightmapCompositeImages",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::COMPUTE,
                (
                    texture_2d(TextureSampleType::Float { filterable: false }),
                    texture_2d(TextureSampleType::Float { filterable: false }),
                    texture_2d(TextureSampleType::Float { filterable: false }),
                    texture_2d(TextureSampleType::Float { filterable: false }),
                    texture_2d(TextureSampleType::Uint),
                    storage_buffer_read_only_sized(
                        false,
                        Some(<[LightingAnimator; MAX_ANIMATORS]>::SHADER_SIZE),
                    ),
                    texture_storage_2d(
                        ANIMATED_LIGHTING_OUTPUT_TEXTURE_FORMAT,
                        StorageTextureAccess::WriteOnly,
                    ),
                ),
            ),
        );

        let irradiance_volume_bind_group_layout = BindGroupLayoutDescriptor::new(
            "IrradianceVolumeCompositeImages",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::COMPUTE,
                (
                    texture_3d(TextureSampleType::Float { filterable: false }),
                    texture_3d(TextureSampleType::Float { filterable: false }),
                    texture_3d(TextureSampleType::Float { filterable: false }),
                    texture_3d(TextureSampleType::Float { filterable: false }),
                    texture_3d(TextureSampleType::Uint),
                    storage_buffer_read_only_sized(
                        false,
                        Some(<[LightingAnimator; MAX_ANIMATORS]>::SHADER_SIZE),
                    ),
                    BindingType::StorageTexture {
                        access: StorageTextureAccess::WriteOnly,
                        format: ANIMATED_LIGHTING_OUTPUT_TEXTURE_FORMAT,
                        view_dimension: TextureViewDimension::D3,
                    }
                    .into_bind_group_layout_entry_builder(),
                ),
            ),
        );

        let globals_bind_group_layout = BindGroupLayoutDescriptor::new(
            "globals",
            &BindGroupLayoutEntries::single(
                ShaderStages::COMPUTE,
                uniform_buffer_sized(false, Some(GlobalsUniform::SHADER_SIZE)),
            ),
        );

        let pipeline_cache = world.resource::<PipelineCache>();

        let lightmap_pipeline = pipeline_cache.queue_compute_pipeline(ComputePipelineDescriptor {
            label: Some("Composite Lightmap Images Pipeline".into()),
            layout: vec![lightmap_bind_group_layout.clone(), globals_bind_group_layout.clone()],
            immediate_size: 0,
            shader: world
                .load_asset("embedded://seismon_bsp/bsp/lighting/composite_lightmaps.wesl"),
            shader_defs: vec![],
            entry_point: Some("main".into()),
            zero_initialize_workgroup_memory: true,
            constants: vec![],
        });

        let irradiance_volume_pipeline =
            pipeline_cache.queue_compute_pipeline(ComputePipelineDescriptor {
                label: Some("Composite Irradiance Volume Images Pipeline".into()),
                layout: vec![
                    irradiance_volume_bind_group_layout.clone(),
                    globals_bind_group_layout.clone(),
                ],
                immediate_size: 0,
                shader: world.load_asset(
                    "embedded://seismon_bsp/bsp/lighting/composite_irradiance_volumes.wesl",
                ),
                shader_defs: vec![],
                entry_point: Some("main".into()),
                zero_initialize_workgroup_memory: true,
                constants: vec![],
            });

        Self {
            lightmap_bind_group_layout: render_device.create_bind_group_layout(
                Some(lightmap_bind_group_layout.label.as_ref()),
                &lightmap_bind_group_layout.entries,
            ),
            irradiance_volume_bind_group_layout: render_device.create_bind_group_layout(
                Some(irradiance_volume_bind_group_layout.label.as_ref()),
                &irradiance_volume_bind_group_layout.entries,
            ),
            globals_bind_group_layout: render_device.create_bind_group_layout(
                Some(globals_bind_group_layout.label.as_ref()),
                &globals_bind_group_layout.entries,
            ),
            lightmap_pipeline,
            irradiance_volume_pipeline,
        }
    }
}

/// Composites animated lighting for all [`AnimatedLighting`] assets. Runs before the camera driver.
pub fn composite_animated_lighting(world: &World, mut render_context: RenderContext) {
    let bind_groups = world.resource::<AnimatedLightingBindGroups>();
    let Some(globals_bind_group) = &bind_groups.globals else { return };
    let pipeline_cache = world.resource::<PipelineCache>();
    let pipeline = world.resource::<AnimatedLightingPipeline>();
    let animated_lighting_assets = world.resource::<RenderAssets<AnimatedLighting>>();
    let gpu_images = world.resource::<RenderAssets<GpuImage>>();

    let mut pass = render_context.command_encoder().begin_compute_pass(&ComputePassDescriptor {
        label: Some("Composite animated lighting"),
        ..default()
    });

    for (id, bind_group) in &bind_groups.values {
        let Some(animated_lighting) = animated_lighting_assets.get(*id) else { continue };
        let Some(output_image) = gpu_images.get(&animated_lighting.output) else { continue };

        // TODO if there is only unanimated styles, and it's already run once, we don't need to run it again!
        match animated_lighting.ty {
            AnimatedLightingType::Lightmap => {
                let Some(pipeline) =
                    pipeline_cache.get_compute_pipeline(pipeline.lightmap_pipeline)
                else {
                    return;
                };

                pass.set_pipeline(pipeline);

                pass.set_bind_group(0, bind_group, &[]);
                pass.set_bind_group(1, globals_bind_group, &[]);

                pass.dispatch_workgroups(
                    output_image.texture_descriptor.size.width.div_ceil(LIGHTMAP_WORKGROUP_SIZE),
                    output_image.texture_descriptor.size.height.div_ceil(LIGHTMAP_WORKGROUP_SIZE),
                    1,
                );
            }

            AnimatedLightingType::IrradianceVolume => {
                let Some(pipeline) =
                    pipeline_cache.get_compute_pipeline(pipeline.irradiance_volume_pipeline)
                else {
                    return;
                };

                pass.set_pipeline(pipeline);

                pass.set_bind_group(0, bind_group, &[]);
                pass.set_bind_group(1, globals_bind_group, &[]);

                pass.dispatch_workgroups(
                    output_image
                        .texture_descriptor
                        .size
                        .width
                        .div_ceil(IRRADIANCE_VOLUME_WORKGROUP_SIZE),
                    output_image
                        .texture_descriptor
                        .size
                        .height
                        .div_ceil(IRRADIANCE_VOLUME_WORKGROUP_SIZE),
                    output_image
                        .texture_descriptor
                        .size
                        .depth_or_array_layers
                        .div_ceil(IRRADIANCE_VOLUME_WORKGROUP_SIZE),
                );
            }
        }
    }
}

use super::*;
use crate::*;
use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use bsp::*;
use lighting::{AnimatedLightingHandle, AnimatedLightingType, new_animated_lighting_output_image};
use ndshape::{RuntimeShape, Shape};
use qbsp::{
    bspx::{LightGridOctree, LightGridSample, LightGridSampleDirection},
    data::bspx::LightGridCell,
};

/// Loads an irradiance volume for each light grid in the BSP (from the `LIGHTGRIDS` BSPX lump if available, else `LIGHTGRID_OCTREE`),
/// spawning a light probe entity for each as a child of `parent` in `world`.
///
/// Light grids are map-global, so this should be called with the world of model 0 (worldspawn).
///
/// The light probes are in TrenchBroom/Quake space, like the rest of the BSP's models, and must be spawned under [`Bsp::transform`].
/// Bevy picks irradiance volume directions using *world-space* normals, so the directional samples are stored assuming that
/// the probe is transformed into Bevy's coordinate system by [`Bsp::transform`].
pub fn load_irradiance_volumes(
    ctx: &mut BspLoadCtx,
    world: &mut World,
    parent: Entity,
) -> Vec<Handle<AnimatedLighting>> {
    if ctx.loader.tb_server.config.no_bsp_lighting {
        return vec![];
    }

    if let Some(light_grids) = &ctx.data.bspx.light_grids {
        light_grids
            .iter()
            .enumerate()
            .map(|(grid_idx, light_grid)| {
                load_irradiance_volume(ctx, world, parent, light_grid, grid_idx)
            })
            .collect()
    } else if let Some(light_grid) = &ctx.data.bspx.light_grid_octree {
        vec![load_irradiance_volume(ctx, world, parent, light_grid, 0)]
    } else {
        vec![]
    }
}

fn load_irradiance_volume<Sample: LightGridSample>(
    ctx: &mut BspLoadCtx,
    world: &mut World,
    parent: Entity,
    light_grid: &LightGridOctree<Sample>,
    grid_idx: usize,
) -> Handle<AnimatedLighting> {
    // The volume's grid is laid out along the light probe's local axes, which are TrenchBroom/Quake axes.
    // Right now we have one irradiance volume per light grid, this means each axis of the grid is limited by the max 3D texture size (2048),
    // with Y limited to 1024 (2x for negative directions), and Z (up) limited to 682 (3x for the 3 axes).
    let grid_mins = light_grid.mins;
    // We add 1 to the size because the volume has to be offset by half a step to line up, and as such sometimes doesn't fill the full space
    let grid_size = light_grid.size + 1;
    let grid_step = light_grid.step;

    let mut input_builders: [Option<IrradianceVolumeBuilder>; 4] = [(); 4].map(|_| None);

    let new_builder = || IrradianceVolumeBuilder::new(grid_size, [0, 0, 0, 255]);

    let mut style_map_builder = IrradianceVolumeBuilder::new(grid_size, [255; 4]);

    for leaf in &light_grid.leafs {
        let leaf_size = leaf.size();

        for x in 0..leaf_size.x {
            for y in 0..leaf_size.y {
                for z in 0..leaf_size.z {
                    let LightGridCell::Filled(samples) = leaf.get_cell(x, y, z) else { continue };
                    let dest = leaf.mins + uvec3(x, y, z);
                    let mut style_map: [u8; 4] = [255; 4];

                    for (slot_idx, sample) in samples.iter().enumerate() {
                        if slot_idx >= 4 {
                            warn!(
                                "Light grid cell at {dest} has more than 4 samples! Data past sample 4 will be thrown away!"
                            );
                            break;
                        }

                        input_builders[slot_idx]
                            .get_or_insert_with(new_builder)
                            .put_sample(dest, *sample);
                        style_map[slot_idx] = sample.style().0;
                    }

                    style_map_builder.put_all(dest, style_map);
                }
            }
        }
    }

    // This is pretty much instructed by FTE docs
    flood_non_filled(&mut input_builders, &mut style_map_builder, &new_builder);

    let full_size = IrradianceVolumeBuilder::full_size(grid_size);

    let mut slot_idx = 0;
    let input = input_builders.map(|builder| {
        let mut image = builder.map(IrradianceVolumeBuilder::build).unwrap_or_else(|| {
            Image::new_fill(
                Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                TextureDimension::D3,
                &[0; 4],
                TextureFormat::Rgba8UnormSrgb,
                RenderAssetUsages::RENDER_WORLD,
            )
        });
        image.sampler = ImageSampler::linear();

        let handle = ctx
            .load_context
            .add_labeled_asset(format!("IrradianceVolume{grid_idx}Slot{slot_idx}"), image);
        slot_idx += 1;
        handle
    });

    let output = ctx.load_context.add_labeled_asset(
        format!("IrradianceVolume{grid_idx}"),
        new_animated_lighting_output_image(
            Extent3d {
                width: full_size.x,
                height: full_size.y,
                depth_or_array_layers: full_size.z,
            },
            TextureDimension::D3,
        ),
    );

    let mut style_map_image = style_map_builder.build();
    style_map_image.texture_descriptor.format = TextureFormat::Rgba8Uint;

    let styles = ctx
        .load_context
        .add_labeled_asset(format!("IrradianceVolume{grid_idx}StyleMap"), style_map_image);

    let animated_lighting_handle = ctx.load_context.add_labeled_asset(
        format!("IrradianceVolume{grid_idx}Animator"),
        AnimatedLighting { ty: AnimatedLightingType::IrradianceVolume, output, input, styles },
    );

    let scale: Vec3 = grid_size.as_vec3() * grid_step;

    // `LightProbe` is added automatically as a required component of `IrradianceVolume`, which is inserted by `BspLightingPlugin::insert_animated_lightmaps`.
    world.spawn((
        Name::new(format!("Light Grid Irradiance Volume {grid_idx}")),
        AnimatedLightingHandle(animated_lighting_handle.clone()),
        Transform { translation: grid_mins + scale / 2. - grid_step / 2., scale, ..default() },
        ChildOf(parent),
    ));

    animated_lighting_handle
}

/// Little helper API to create irradiance volumes for BSPs.
#[derive(Clone)]
struct IrradianceVolumeBuilder {
    size: UVec3,
    full_shape: RuntimeShape<u32, 3>,
    data: Vec<[u8; 4]>,
    filled: Vec<bool>,
}
impl IrradianceVolumeBuilder {
    pub fn new(size: UVec3, default_color: [u8; 4]) -> Self {
        let size: UVec3 = size;
        let full_size = Self::full_size(size);
        let shape = RuntimeShape::<u32, 3>::new(full_size.to_array());
        let vec_size = shape.usize();
        Self {
            size,
            full_shape: shape,
            data: vec![default_color; vec_size],
            filled: vec![false; vec_size],
        }
    }

    pub fn full_size(size: UVec3) -> UVec3 {
        uvec3(size.x, size.y * 2, size.z * 3)
    }

    pub fn delinearize(&self, idx: usize) -> (UVec3, IrradianceVolumeDirection) {
        let pos = UVec3::from_array(Shape::delinearize(&self.full_shape, idx as u32));
        let grid_offset = uvec3(0, pos.y / self.size.y, pos.z / self.size.z);
        let dir = IrradianceVolumeDirection::from_offset(grid_offset).expect("idx out of bounds");

        (pos - grid_offset * self.size, dir)
    }

    pub fn linearize(&self, pos: UVec3, dir: IrradianceVolumeDirection) -> usize {
        let mut pos: UVec3 = pos;
        pos += dir.offset() * self.size;
        Shape::linearize(&self.full_shape, [pos.x, pos.y, pos.z]) as usize
    }

    #[inline]
    #[track_caller]
    fn put(&mut self, pos: UVec3, dir: IrradianceVolumeDirection, color: [u8; 4]) {
        let idx = self.linearize(pos, dir);

        self.data[idx] = color;
        self.filled[idx] = true;
    }

    /// It's own function to make the usages below single-line.
    #[inline]
    #[track_caller]
    fn put3(&mut self, pos: UVec3, dir: IrradianceVolumeDirection, color: [u8; 3]) {
        let [r, g, b] = color;
        self.put(pos, dir, [r, g, b, 255]);
    }

    /// Puts a light grid sample at `pos` (in light probe local, TrenchBroom/Quake, axes).
    ///
    /// Bevy samples irradiance volume directions using *world-space* normals. As the light probe is transformed into Bevy space by [`Bsp::transform`],
    /// we map each Bevy world direction to the corresponding TrenchBroom/Quake direction here.
    #[inline]
    #[track_caller]
    pub fn put_sample(&mut self, pos: UVec3, sample: impl LightGridSample) {
        self.put3(pos, IrradianceVolumeDirection::X, sample.sample(LightGridSampleDirection::NegY));
        self.put3(pos, IrradianceVolumeDirection::Y, sample.sample(LightGridSampleDirection::PosZ));
        self.put3(pos, IrradianceVolumeDirection::Z, sample.sample(LightGridSampleDirection::NegX));
        self.put3(
            pos,
            IrradianceVolumeDirection::NEG_X,
            sample.sample(LightGridSampleDirection::PosY),
        );
        self.put3(
            pos,
            IrradianceVolumeDirection::NEG_Y,
            sample.sample(LightGridSampleDirection::NegZ),
        );
        self.put3(
            pos,
            IrradianceVolumeDirection::NEG_Z,
            sample.sample(LightGridSampleDirection::PosX),
        );
    }

    #[inline]
    #[track_caller]
    pub fn put_all(&mut self, pos: UVec3, color: [u8; 4]) {
        self.put(pos, IrradianceVolumeDirection::X, color);
        self.put(pos, IrradianceVolumeDirection::Y, color);
        self.put(pos, IrradianceVolumeDirection::Z, color);
        self.put(pos, IrradianceVolumeDirection::NEG_X, color);
        self.put(pos, IrradianceVolumeDirection::NEG_Y, color);
        self.put(pos, IrradianceVolumeDirection::NEG_Z, color);
    }

    pub fn build(self) -> Image {
        Image::new(
            Extent3d {
                width: self.size.x,
                height: self.size.y * 2,
                depth_or_array_layers: self.size.z * 3,
            },
            TextureDimension::D3,
            self.data.into_flattened(),
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        )
    }
}

/// Sets non-filled cells to the average of its neighboring filled cells. If the cell has no neighboring filled cell, nothing changes.
fn flood_non_filled(
    input_builders: &mut [Option<IrradianceVolumeBuilder>; 4],
    style_map_builder: &mut IrradianceVolumeBuilder,
    new_builder: &impl Fn() -> IrradianceVolumeBuilder,
) {
    assert!(input_builders.iter().flatten().map(|builder| builder.data.len()).all_equal());
    assert!(
        input_builders.iter().flatten().all(|builder| builder.data.len() == builder.filled.len())
    );
    let Some(builder) = input_builders.iter().flatten().next() else { return };
    let builder = builder.clone();

    for (i, filled) in builder.filled.iter().copied().enumerate() {
        if filled {
            continue;
        }

        let (pos, dir) = builder.delinearize(i);
        let min = pos.saturating_sub(UVec3::splat(1));
        let max = (pos + 1).min(builder.size - 1);

        #[derive(Clone, Copy)]
        struct Sample {
            color: [u16; 4],
            style: LightmapStyle,
            contributors: u16,
        }

        let mut dst_samples =
            [Sample { color: [0; 4], style: LightmapStyle::NONE, contributors: 0 }; 4];

        for x in min.x..=max.x {
            for y in min.y..=max.y {
                for z in min.z..=max.z {
                    // For each cell around this one
                    let offset_idx = builder.linearize(uvec3(x, y, z), dir);

                    if builder.filled[offset_idx] {
                        let contributing_styles =
                            style_map_builder.data[offset_idx].map(LightmapStyle);

                        for slot in 0..4 {
                            if contributing_styles[slot] == LightmapStyle::NONE {
                                continue;
                            }
                            let Some(input_builder) = &input_builders[slot] else { continue };

                            for sample in &mut dst_samples {
                                // This slot isn't being used yet, let's fill it initially.
                                if sample.style == LightmapStyle::NONE {
                                    sample.style = contributing_styles[slot];
                                    sample.contributors = 1;
                                    sample.color = input_builder.data[offset_idx].map(Into::into);
                                    break;
                                }

                                if sample.style != contributing_styles[slot] {
                                    continue;
                                }

                                // This is an existing sample that matches our style, let's add to it!
                                sample.contributors += 1;

                                #[allow(clippy::needless_range_loop)]
                                for color_channel in 0..4 {
                                    sample.color[color_channel] +=
                                        input_builder.data[offset_idx][color_channel] as u16;
                                }

                                break;
                            }
                        }
                    }
                }
            }
        }

        for slot in 0..4 {
            let sample = dst_samples[slot];
            if sample.contributors == 0 {
                continue;
            }
            // Average 'em
            let slot_builder = input_builders[slot].get_or_insert_with(new_builder);
            slot_builder.data[i] = sample.color.map(|x| (x / sample.contributors) as u8);
            slot_builder.filled[i] = true;
        }
        style_map_builder.data[i] = dst_samples.map(|sample| sample.style.0);
        style_map_builder.filled[i] = true;
    }
}

#[derive(Clone, Copy)]
struct IrradianceVolumeDirection(UVec3);
impl IrradianceVolumeDirection {
    pub fn from_offset(offset: UVec3) -> Option<Self> {
        if offset.x != 0 || !(0..=1).contains(&offset.y) || !(0..=2).contains(&offset.z) {
            None
        } else {
            Some(Self(offset))
        }
    }

    #[inline]
    pub fn offset(&self) -> UVec3 {
        self.0
    }

    pub const X: Self = Self(uvec3(0, 0, 0));
    pub const Y: Self = Self(uvec3(0, 0, 1));
    pub const Z: Self = Self(uvec3(0, 0, 2));
    pub const NEG_X: Self = Self(uvec3(0, 1, 0));
    pub const NEG_Y: Self = Self(uvec3(0, 1, 1));
    pub const NEG_Z: Self = Self(uvec3(0, 1, 2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::BevyTrenchbroomCoordinateConversions;
    use qbsp::bspx::DirectionalLightGridSample;

    /// Bevy samples irradiance volume directions with world-space normals, so each Quake-space light grid direction must end up
    /// in the irradiance volume direction it maps to under the TrenchBroom to Bevy conversion used by [`Bsp::transform`].
    #[test]
    fn directional_samples_match_coordinate_conversion() {
        let quake_directions = [
            (LightGridSampleDirection::PosX, Vec3::X),
            (LightGridSampleDirection::NegX, Vec3::NEG_X),
            (LightGridSampleDirection::PosY, Vec3::Y),
            (LightGridSampleDirection::NegY, Vec3::NEG_Y),
            (LightGridSampleDirection::PosZ, Vec3::Z),
            (LightGridSampleDirection::NegZ, Vec3::NEG_Z),
        ];
        let bevy_directions = [
            (Vec3::X, IrradianceVolumeDirection::X),
            (Vec3::Y, IrradianceVolumeDirection::Y),
            (Vec3::Z, IrradianceVolumeDirection::Z),
            (Vec3::NEG_X, IrradianceVolumeDirection::NEG_X),
            (Vec3::NEG_Y, IrradianceVolumeDirection::NEG_Y),
            (Vec3::NEG_Z, IrradianceVolumeDirection::NEG_Z),
        ];

        // A distinct color per Quake direction.
        let mut colors = [[0; 3]; 6];
        for (direction, _) in quake_directions {
            colors[direction as usize] = [direction as u8 * 10 + 10, 0, 0];
        }
        let sample = DirectionalLightGridSample { style: LightmapStyle(0), colors };

        let mut builder = IrradianceVolumeBuilder::new(UVec3::ONE, [0; 4]);
        builder.put_sample(UVec3::ZERO, sample);

        for (quake_direction, quake_vec) in quake_directions {
            let bevy_vec = quake_vec.trenchbroom_to_bevy();
            let (_, volume_direction) = bevy_directions
                .iter()
                .find(|(vec, _)| *vec == bevy_vec)
                .expect("Conversion should map axes to axes");

            assert_eq!(
                builder.data[builder.linearize(UVec3::ZERO, *volume_direction)][0],
                sample.colors[quake_direction as usize][0],
                "Quake direction {quake_direction:?} (Bevy {bevy_vec}) stored in the wrong irradiance volume direction",
            );
        }
    }
}

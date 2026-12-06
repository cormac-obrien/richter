//! Conversion of MDL keyframes into a vertex animation texture (VAT) for `bevy_open_vat`.
//!
//! The model becomes a single indexed [`Mesh`] whose positions are all zero, plus an [`Image`]
//! with one row per pose and one column per mesh vertex. The VAT shader adds the decoded texel to
//! the (zero) rest position, so the texture holds the absolute MDL vertex positions.
//!
//! # Encoding
//!
//! The shader decodes a texel as `blender_to_bevy(min + texel * (max - min))`, where
//! `blender_to_bevy((x, y, z)) = (x, z, -y)`. MDL vertices are raw bytes in `0..=255` (scaled by
//! the model's root transform), so with `min = (0, -255, 0)` and `max = (255, 0, 255)` a vertex
//! `(x, y, z)` is stored exactly in an `Rgba8Unorm` texel as `(x, 255 - z, y)`.
//!
//! Normals live in the lower half of the texture, as the shader expects, encoded as
//! `n * 0.5 + 0.5` after the inverse of the same swizzle.
//!
//! # Row layout
//!
//! Rows follow OpenVAT's clip convention, so that clips which blend between poses can be added
//! later without changing the texture: row 0 is padding, and a frame with poses `p0..pn` starting
//! at `start` stores `p1..pn` in rows `start + 1 ..= start + n - 1` and `p0` in row
//! `end = start + n`. The next frame starts at `end`. A looping clip `start..end` therefore plays
//! the frame's poses in order, and consecutive single-pose frames occupy consecutive rows.

use std::collections::HashMap;

use bevy_asset::RenderAssetUsages;
use bevy_image::Image;
use bevy_math::{UVec2, Vec3};
use bevy_mesh::{Indices, Mesh, MeshCompressionArgs, PrimitiveTopology};
use bevy_open_vat::asset::{OsRemap, RemapInfo, VatAnimationClip};
use bevy_reflect::Reflect;
use bevy_render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use crate::{
    MdlFileError,
    read::{Animation, Texcoord, TriFace},
};

/// The widest VAT texture we create (Bevy's default `max_texture_dimension_2d`).
pub const MAX_VAT_WIDTH: u32 = 8192;

/// Lower bound of the encoded offsets, in the shader's (Blender) space.
pub const VAT_MIN: [f32; 3] = [0., -255., 0.];
/// Upper bound of the encoded offsets, in the shader's (Blender) space.
pub const VAT_MAX: [f32; 3] = [255., 0., 255.];

/// The texture rows of one MDL frame, in OpenVAT's clip convention: the frame's poses occupy rows
/// `start + 1 ..= end`, with its first pose in row `end`.
#[derive(Reflect, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRows {
    pub start: u32,
    pub end: u32,
}

impl FrameRows {
    /// The row holding pose `pose` of this frame.
    pub fn pose_row(&self, pose: usize) -> u32 {
        if pose == 0 { self.end } else { self.start + pose as u32 }
    }
}

/// A clip that shows the pose stored in `row`, without animating or blending.
pub fn pose_clip(row: u32) -> VatAnimationClip {
    VatAnimationClip { start_frame: row - 1, end_frame: row, frame_rate: 1., looping: true }
}

pub struct VatBuild {
    /// The indexed mesh, with zero positions, MDL texture UVs in `UV_0` and VAT lookup
    /// coordinates in `UV_1`.
    pub mesh: Mesh,
    /// The VAT texture: positions in the top half, normals in the bottom half.
    pub image: Image,
    pub remap: RemapInfo,
    /// The rows of each MDL frame, by frame number.
    pub frames: Vec<FrameRows>,
    /// Number of pose rows (half the texture height).
    pub rows: u32,
}

fn poses(anim: &Animation) -> Vec<&[Vec3]> {
    match anim {
        Animation::Static(mesh) => vec![mesh.vertices()],
        Animation::Animated(group) => group.frames().iter().map(|f| f.vertices()).collect(),
    }
}

/// Smooth per-vertex normals of a pose, averaged over the faces around each MDL vertex.
///
/// Computed in the MDL's byte space, so that the model transform's (non-uniform) scale is applied
/// to them like to any other mesh normal.
fn pose_normals(vertices: &[Vec3], tris: &[TriFace]) -> Vec<Vec3> {
    let mut normals = vec![Vec3::ZERO; vertices.len()];

    for tri in tris {
        let [a, b, c] = tri.indices().map(|i| i as usize);
        // MDL triangles wind clockwise seen from the front.
        let normal = (vertices[c] - vertices[a]).cross(vertices[b] - vertices[a]);
        for i in [a, b, c] {
            normals[i] += normal;
        }
    }

    normals.into_iter().map(|n| n.try_normalize().unwrap_or(Vec3::Z)).collect()
}

fn encode_position(v: Vec3) -> [u8; 4] {
    [v.x as u8, 255 - v.z as u8, v.y as u8, 255]
}

fn encode_normal(n: Vec3) -> [u8; 4] {
    let n = Vec3::new(n.x, -n.z, n.y) * 0.5 + 0.5;
    let n = (n * 255.).round();
    [n.x as u8, n.y as u8, n.z as u8, 255]
}

pub fn build_vat(
    texture_size: UVec2,
    texcoords: &[Texcoord],
    tris: &[TriFace],
    animations: &[Animation],
) -> Result<VatBuild, MdlFileError> {
    if animations.is_empty() {
        return Err(MdlFileError::NoMeshes);
    }

    // One column per distinct (vertex, UV) corner: seam vertices on back faces get their own.
    let mut columns: Vec<(usize, [f32; 2])> = Vec::new();
    let mut column_of = HashMap::<(u32, [u32; 2]), u32>::new();
    let mut indices = Vec::with_capacity(tris.len() * 3);
    for tri in tris {
        // MDL triangles wind clockwise seen from the front, but Bevy's front faces are
        // counter-clockwise.
        let [a, b, c] = *tri.indices();
        for vertex in [a, c, b] {
            let uv = texcoords[vertex as usize].to_bevy(texture_size, tri.faces_front());
            let column =
                *column_of.entry((vertex, [uv.x.to_bits(), uv.y.to_bits()])).or_insert_with(|| {
                    columns.push((vertex as usize, uv.to_array()));
                    columns.len() as u32 - 1
                });
            indices.push(column);
        }
    }

    let width = columns.len() as u32;
    if width == 0 {
        return Err(MdlFileError::NoMeshes);
    }
    if width > MAX_VAT_WIDTH {
        return Err(MdlFileError::TooManyVertices { count: width });
    }

    // Lay out the pose rows (see the module docs).
    let first_pose = poses(&animations[0])[0];
    let mut rows: Vec<&[Vec3]> = vec![first_pose];
    let frames = animations
        .iter()
        .map(|anim| {
            let poses = poses(anim);
            let start = rows.len() as u32 - 1;
            rows.extend_from_slice(&poses[1..]);
            rows.push(poses[0]);
            FrameRows { start, end: start + poses.len() as u32 }
        })
        .collect::<Vec<_>>();
    let row_count = rows.len() as u32;

    let mut data = vec![0u8; (width * row_count * 2 * 4) as usize];
    let (position_half, normal_half) = data.split_at_mut((width * row_count * 4) as usize);
    for (row, vertices) in rows.iter().enumerate() {
        let normals = pose_normals(vertices, tris);
        let row_start = row * width as usize * 4;
        for (column, &(vertex, _)) in columns.iter().enumerate() {
            let texel = row_start + column * 4..row_start + column * 4 + 4;
            position_half[texel.clone()].copy_from_slice(&encode_position(vertices[vertex]));
            normal_half[texel].copy_from_slice(&encode_normal(normals[vertex]));
        }
    }

    let image = Image::new(
        Extent3d { width, height: row_count * 2, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );

    let height = (row_count * 2) as f32;
    // `bevy_open_vat`'s AABB system inspects the mesh's attributes on the CPU (and panics if
    // they were dropped after upload), so keep a main-world copy.
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0f32; 3]; width as usize]);
    // Placeholder: the VAT shader reads the real normals from the texture, but the attribute
    // enables the normal-dependent shader paths.
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0f32, 0., 1.]; width as usize]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        columns.iter().map(|&(_, uv)| uv).collect::<Vec<_>>(),
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_1,
        (0..width).map(|c| [(c as f32 + 0.5) / width as f32, 0.5 / height]).collect::<Vec<_>>(),
    );
    mesh.insert_indices(Indices::U32(indices));
    let mesh =
        mesh.compressed_mesh(&MeshCompressionArgs::regular()).unwrap_or_else(|(mesh, errs)| {
            bevy_log::warn!("Could not compress mdl: {errs:?}");
            mesh
        });

    Ok(VatBuild {
        mesh,
        image,
        remap: RemapInfo {
            os_remap: OsRemap { min: VAT_MIN, max: VAT_MAX, frames: row_count },
            animations: Default::default(),
        },
        frames,
        rows: row_count,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::read::{AnimatedMesh, Mesh as MdlMesh};

    const TEX: UVec2 = UVec2::new(8, 8);

    /// A tetrahedron with one seam vertex, posed by offsetting it by `offset`.
    fn tetra(offset: f32) -> Vec<Vec3> {
        [[10., 10., 10.], [200., 10., 10.], [10., 200., 10.], [10., 10., 200.]]
            .map(|v| Vec3::from(v) + offset)
            .to_vec()
    }

    fn texcoords() -> Vec<Texcoord> {
        vec![
            Texcoord::new(true, 0, 0),
            Texcoord::new(false, 1, 0),
            Texcoord::new(false, 0, 1),
            Texcoord::new(false, 1, 1),
        ]
    }

    /// Clockwise seen from outside, as in MDL files.
    fn tris() -> Vec<TriFace> {
        vec![
            TriFace::new(true, [0, 1, 2]),
            TriFace::new(false, [0, 3, 1]),
            TriFace::new(true, [0, 2, 3]),
            TriFace::new(true, [1, 3, 2]),
        ]
    }

    fn animations() -> Vec<Animation> {
        vec![
            Animation::Static(MdlMesh::new("a", tetra(0.))),
            Animation::Animated(AnimatedMesh::new(vec![
                (Duration::from_millis(100), tetra(1.)),
                (Duration::from_millis(100), tetra(2.)),
                (Duration::from_millis(100), tetra(3.)),
            ])),
            Animation::Static(MdlMesh::new("b", tetra(4.))),
            Animation::Static(MdlMesh::new("c", tetra(5.))),
        ]
    }

    fn build() -> VatBuild {
        build_vat(TEX, &texcoords(), &tris(), &animations()).unwrap()
    }

    fn texel(build: &VatBuild, column: u32, row: u32) -> [u8; 4] {
        let width = build.image.width();
        let i = ((row * width + column) * 4) as usize;
        build.image.data.as_ref().unwrap()[i..i + 4].try_into().unwrap()
    }

    /// The shader's position decode, for a zero rest position.
    fn decode_position(texel: [u8; 4]) -> Vec3 {
        let encoded = Vec3::new(texel[0] as f32, texel[1] as f32, texel[2] as f32) / 255.;
        let offset = Vec3::from(VAT_MIN) + encoded * (Vec3::from(VAT_MAX) - Vec3::from(VAT_MIN));
        Vec3::new(offset.x, offset.z, -offset.y)
    }

    fn decode_normal(texel: [u8; 4]) -> Vec3 {
        let n = Vec3::new(texel[0] as f32, texel[1] as f32, texel[2] as f32) / 255. * 2. - 1.;
        Vec3::new(n.x, n.z, -n.y)
    }

    fn vat_column_vertices(build: &VatBuild) -> Vec<usize> {
        // Recover each column's MDL vertex from its (unique) position in frame 0.
        let first = tetra(0.);
        (0..build.image.width())
            .map(|c| {
                let p = decode_position(texel(build, c, build.frames[0].end));
                first.iter().position(|v| *v == p).unwrap()
            })
            .collect()
    }

    #[test]
    fn row_layout() {
        let build = build();
        assert_eq!(
            build.frames,
            [
                FrameRows { start: 0, end: 1 },
                FrameRows { start: 1, end: 4 },
                FrameRows { start: 4, end: 5 },
                FrameRows { start: 5, end: 6 },
            ]
        );
        assert_eq!(build.rows, 7);
        assert_eq!(build.remap.os_remap.frames, 7);
        assert_eq!(build.image.height(), 14);

        // Every pose clip shows the row holding that pose.
        let columns = vat_column_vertices(&build);
        for (frame, offsets) in [(0, vec![0.]), (1, vec![1., 2., 3.]), (2, vec![4.]), (3, vec![5.])]
        {
            for (pose, offset) in offsets.into_iter().enumerate() {
                let row = build.frames[frame].pose_row(pose);
                let clip = pose_clip(row);
                assert_eq!(clip.frame_count(), 1);
                assert_eq!(clip.end_frame, row);
                for (column, &vertex) in columns.iter().enumerate() {
                    assert_eq!(
                        decode_position(texel(&build, column as u32, row)),
                        tetra(offset)[vertex],
                        "frame {frame} pose {pose}"
                    );
                }
            }
        }

        // Padding row holds the first pose.
        assert_eq!(texel(&build, 0, 0), texel(&build, 0, 1));
    }

    #[test]
    fn positions_round_trip_exactly() {
        let anims = vec![Animation::Static(MdlMesh::new(
            "edges",
            vec![
                Vec3::new(0., 0., 0.),
                Vec3::new(255., 255., 255.),
                Vec3::new(1., 128., 254.),
                Vec3::new(37., 0., 255.),
            ],
        ))];
        let build = build_vat(TEX, &texcoords(), &tris(), &anims).unwrap();
        let Animation::Static(mesh) = &anims[0] else { unreachable!() };
        let mut found = 0;
        for c in 0..build.image.width() {
            let p = decode_position(texel(&build, c, 1));
            assert!(mesh.vertices().contains(&p), "{p} not an input vertex");
            found += 1;
        }
        assert_eq!(found, build.image.width());
    }

    #[test]
    fn normals_are_unit_and_point_outwards() {
        let build = build();
        let columns = vat_column_vertices(&build);
        let centroid = tetra(0.).iter().sum::<Vec3>() / 4.;
        let frame = build.frames[0].end;
        for (column, &vertex) in columns.iter().enumerate() {
            let n = decode_normal(texel(&build, column as u32, build.rows + frame));
            assert!((n.length() - 1.).abs() < 0.02, "normal {n} not unit length");
            assert!(n.dot(tetra(0.)[vertex] - centroid) > 0., "normal {n} points inwards");
        }
    }

    /// Bevy's front faces are counter-clockwise, so every triangle must wind counter-clockwise
    /// seen from outside the model.
    #[test]
    fn triangles_wind_counter_clockwise_from_outside() {
        let build = build();
        let columns = vat_column_vertices(&build);
        let positions = tetra(0.);
        let centroid = positions.iter().sum::<Vec3>() / 4.;
        let indices: Vec<usize> = build.mesh.indices().unwrap().iter().collect();
        assert_eq!(indices.len(), tris().len() * 3);
        for tri in indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|column| positions[columns[column]]);
            let facing = (b - a).cross(c - a);
            assert!(facing.dot((a + b + c) / 3. - centroid) > 0., "{tri:?} winds clockwise");
        }
    }

    /// Reads `name` from `PAK0.PAK` in `$SEISMON_QUAKE_DIR`, or `None` if the variable is unset.
    fn pak_file(name: &str) -> Option<Vec<u8>> {
        let dir = std::env::var_os("SEISMON_QUAKE_DIR")?;
        let pak = std::fs::read(std::path::Path::new(&dir).join("PAK0.PAK")).unwrap();
        let i32_at = |at: usize| i32::from_le_bytes(pak[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(&pak[0..4], b"PACK");
        let (dir_offset, dir_len) = (i32_at(4), i32_at(8));
        let entry = pak[dir_offset..dir_offset + dir_len]
            .as_chunks::<64>()
            .0
            .iter()
            .find(|entry| entry[..56].split(|&b| b == 0).next() == Some(name.as_bytes()))
            .unwrap_or_else(|| panic!("{name} not in PAK0.PAK"));
        let offset = i32::from_le_bytes(entry[56..60].try_into().unwrap()) as usize;
        let len = i32::from_le_bytes(entry[60..64].try_into().unwrap()) as usize;
        Some(pak[offset..offset + len].to_vec())
    }

    /// Runs whenever `SEISMON_QUAKE_DIR` is set, and skips otherwise.
    #[test]
    fn real_models() {
        for name in ["progs/player.mdl", "progs/flame2.mdl", "progs/v_shot.mdl", "progs/ogre.mdl"] {
            let Some(bytes) = pak_file(name) else {
                eprintln!("SEISMON_QUAKE_DIR not set, skipping");
                return;
            };
            let mut reader = bevy_asset::io::SliceReader::new(&bytes);
            let raw =
                futures::executor::block_on(crate::read::load(&mut reader)).into_result().unwrap();
            let build = build_vat(
                UVec2::new(raw.texture_width(), raw.texture_height()),
                raw.texcoords(),
                raw.polygons(),
                raw.animations(),
            )
            .unwrap();

            let pose_count: usize = raw.animations().iter().map(|a| poses(a).len()).sum();
            assert_eq!(build.rows as usize, pose_count + 1, "{name}");
            assert_eq!(build.frames.len(), raw.animations().len(), "{name}");
            assert!(build.image.width() >= raw.texcoords().len() as u32, "{name}");

            // Most normals of the first pose should point away from the model's centre.
            let vertices = poses(&raw.animations()[0])[0];
            let centre = vertices.iter().sum::<Vec3>() / vertices.len() as f32;
            let normals = pose_normals(vertices, raw.polygons());
            let outwards =
                vertices.iter().zip(&normals).filter(|(v, n)| n.dot(**v - centre) > 0.).count();
            assert!(
                outwards * 10 > vertices.len() * 7,
                "{name}: only {outwards}/{} normals point outwards",
                vertices.len()
            );
            eprintln!(
                "{name}: {}x{} VAT, {} frames, {outwards}/{} outward normals",
                build.image.width(),
                build.image.height(),
                build.frames.len(),
                vertices.len()
            );
        }
    }

    #[test]
    fn too_many_vertices() {
        let count = MAX_VAT_WIDTH + 1;
        let texcoords: Vec<_> = (0..count).map(|i| Texcoord::new(false, i, 0)).collect();
        let vertices = vec![Vec3::ZERO; count as usize];
        let tris: Vec<_> =
            (0..count).map(|i| TriFace::new(true, [i, (i + 1) % count, (i + 2) % count])).collect();
        let anims = vec![Animation::Static(MdlMesh::new("big", vertices))];
        assert!(matches!(
            build_vat(UVec2::new(count, 1), &texcoords, &tris, &anims),
            Err(MdlFileError::TooManyVertices { count: c }) if c == count
        ));
    }
}

//! The light level at a point in the world, from the BSP's lightmaps, like Quake's `R_LightPoint`.
//!
//! This is a query over [`BspData`] on the CPU (for CSQC's `getlight`), not part of rendering.
//! Quake traces down from the point and uses the lightmap of the first lit surface that it
//! reaches, scaled by each of the surface's lightstyles.
//!
//! BSPX's decoupled lightmaps (`DECOUPLED_LM`) aren't supported: surfaces are always sampled with
//! their texture projection, as in vanilla Quake.

use bevy::math::{Vec2, Vec3};
use qbsp::{
    BspData,
    data::{lighting::LightmapStyle, models::BspFace, nodes::BspNodeRef, texture::BspTexFlags},
};

/// How far below the point Quake looks for a surface.
pub const LIGHT_POINT_DISTANCE: f32 = 2048.;

/// The size of a lightmap texel, in texture space.
const LIGHTMAP_TEXEL: f32 = 16.;

/// A face's lightmap extents, as in Quake's `CalcSurfaceExtents`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightmapExtents {
    /// The texture coordinates of the lightmap's first texel, which are multiples of 16.
    pub texture_mins: Vec2,
    /// The size of the lightmap, in texture space (multiples of 16).
    pub extents: Vec2,
}

impl LightmapExtents {
    /// The extents of the lightmap of a face whose vertices have the texture coordinates `coords`.
    pub fn from_coords(coords: impl IntoIterator<Item = Vec2>) -> Self {
        let (min, max) = coords
            .into_iter()
            .fold((Vec2::INFINITY, Vec2::NEG_INFINITY), |(min, max), st| (min.min(st), max.max(st)));
        let bmins = (min / LIGHTMAP_TEXEL).floor();
        let bmaxs = (max / LIGHTMAP_TEXEL).ceil();
        Self {
            texture_mins: bmins * LIGHTMAP_TEXEL,
            extents: (bmaxs - bmins) * LIGHTMAP_TEXEL,
        }
    }

    /// The lightmap's size in texels.
    pub fn size(&self) -> (usize, usize) {
        let texels = |extent: f32| (extent as usize >> 4) + 1;
        (texels(self.extents.x), texels(self.extents.y))
    }

    /// The index of the texel (relative to the start of the lightmap) at the texture coordinates
    /// `st`, or `None` if `st` is outside it.
    pub fn texel(&self, st: Vec2) -> Option<usize> {
        let local = st - self.texture_mins;
        if local.x < 0. || local.y < 0. || local.x > self.extents.x || local.y > self.extents.y {
            return None;
        }
        let (ds, dt) = (local.x as usize >> 4, local.y as usize >> 4);
        Some(dt * self.size().0 + ds)
    }
}

/// The light of `face` at `point`, which is on its plane, with lightstyles weighted by `style`.
///
/// Returns `None` if `point` is outside the face's lightmap, or `Some(Vec3::ZERO)` if the face has
/// no lightmap (as Quake does).
fn face_light(
    bsp: &BspData,
    face: &BspFace,
    point: Vec3,
    style: &impl Fn(LightmapStyle) -> f32,
) -> Option<Vec3> {
    let tex_info = bsp.tex_info.get(face.texture_info_idx.0 as usize)?;
    // Sky and liquids aren't lightmapped.
    if tex_info.flags.texture_flags == Some(BspTexFlags::Special) {
        return None;
    }
    let projection = &tex_info.projection;
    let extents = LightmapExtents::from_coords(face.vertices(bsp).map(|v| projection.project(v)));
    let texel = extents.texel(projection.project(point))?;

    let (Some(lighting), Ok(offset)) = (&bsp.lighting, usize::try_from(face.lightmap_offset.pixels))
    else {
        return Some(Vec3::ZERO);
    };
    let (width, height) = extents.size();
    let mut light = Vec3::ZERO;
    for (i, &lightmap_style) in face
        .lightmap_styles
        .iter()
        .take_while(|s| **s != LightmapStyle::NONE)
        .enumerate()
    {
        let Some(rgb) = lighting.get(offset + i * width * height + texel) else {
            break;
        };
        light += Vec3::from(rgb.map(f32::from)) * style(lightmap_style);
    }
    Some(light)
}

/// Quake's `RecursiveLightPoint`: the light of the first surface crossed by the line from `start`
/// to `end` through `node`, or `None` if it doesn't cross a surface.
fn recursive_light_point(
    bsp: &BspData,
    node: BspNodeRef,
    start: Vec3,
    end: Vec3,
    style: &impl Fn(LightmapStyle) -> f32,
) -> Option<Vec3> {
    let BspNodeRef::Node(index) = node else {
        return None;
    };
    let node = bsp.nodes.get(index as usize)?;
    let plane = bsp.planes.get(node.plane_idx as usize)?;
    let front = plane.point_side(start);
    let back = plane.point_side(end);
    let side = front < 0.;

    let (near, far) = if side { (*node.back, *node.front) } else { (*node.front, *node.back) };
    if (back < 0.) == side {
        return recursive_light_point(bsp, near, start, end, style);
    }

    let mid = start + (end - start) * (front / (front - back));
    if let Some(light) = recursive_light_point(bsp, near, start, mid, style) {
        return Some(light);
    }

    let faces = node.face_idx.0..node.face_idx.0 + node.face_num.0;
    for face in faces.filter_map(|i| bsp.faces.get(i as usize)) {
        if let Some(light) = face_light(bsp, face, mid, style) {
            return Some(light);
        }
    }

    recursive_light_point(bsp, far, mid, end, style)
}

/// The light at `point` in the world model of `bsp`, on Quake's scale (where 255 is fully lit by
/// a lightmap at normal brightness), with lightstyles weighted by `style`. Points above no
/// surface are dark.
pub fn light_point(bsp: &BspData, point: Vec3, style: impl Fn(LightmapStyle) -> f32) -> Vec3 {
    let Some(model) = bsp.models.first() else {
        return Vec3::ZERO;
    };
    let end = point - Vec3::Z * LIGHT_POINT_DISTANCE;
    recursive_light_point(bsp, model.hulls.root, point, end, &style).unwrap_or(Vec3::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extents_are_snapped_to_texels() {
        let extents = LightmapExtents::from_coords([
            Vec2::new(-5., 3.),
            Vec2::new(40., 3.),
            Vec2::new(40., 20.),
        ]);
        assert_eq!(extents.texture_mins, Vec2::new(-16., 0.));
        assert_eq!(extents.extents, Vec2::new(64., 32.));
        assert_eq!(extents.size(), (5, 3));
    }

    #[test]
    fn texels_are_row_major() {
        let extents = LightmapExtents { texture_mins: Vec2::new(-16., 0.), extents: Vec2::new(64., 32.) };
        assert_eq!(extents.texel(Vec2::new(-16., 0.)), Some(0));
        assert_eq!(extents.texel(Vec2::new(1., 0.)), Some(1));
        assert_eq!(extents.texel(Vec2::new(-16., 17.)), Some(5));
        assert_eq!(extents.texel(Vec2::new(48., 32.)), Some(14));
        assert_eq!(extents.texel(Vec2::new(-17., 0.)), None);
        assert_eq!(extents.texel(Vec2::new(0., 33.)), None);
    }
}

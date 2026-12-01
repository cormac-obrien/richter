use std::{io, time::Duration};

use bevy_transform::components::Transform;
use futures::AsyncReadExt;
use futures_byteorder::{AsyncReadBytes, LittleEndian};
use num_traits::FromPrimitive as _;
use seismon_utils::{
    model::{ModelFlags, SyncType},
    read_f32_3_async,
};

use bevy_log as log;
use bevy_math::{UVec2, Vec2, Vec3};

use snafu::OptionExt as _;

use crate::{KeyframeNameTooLongSnafu, MdlFileError};

pub const MAGIC: i32 = i32::from_le_bytes(*b"IDPO");
pub const VERSION: i32 = 6;

#[derive(Clone, Debug)]
pub struct StaticTexture {
    indices: Vec<u8>,
}

impl StaticTexture {
    /// Returns the indexed colors of this texture.
    pub fn indices(&self) -> &[u8] {
        &self.indices
    }
}

#[derive(Clone, Debug)]
pub struct AnimatedTextureFrame {
    duration: Duration,
    indices: Vec<u8>,
}

impl AnimatedTextureFrame {
    /// Returns the duration of this frame.
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the indexed colors of this texture.
    pub fn indices(&self) -> &[u8] {
        &self.indices
    }
}

#[derive(Clone, Debug)]
pub struct AnimatedTexture {
    frames: Vec<AnimatedTextureFrame>,
}

impl AnimatedTexture {
    pub fn frames(&self) -> &[AnimatedTextureFrame] {
        &self.frames
    }
}

#[derive(Clone, Debug)]
pub enum Texture {
    Static(StaticTexture),
    Animated(AnimatedTexture),
}

#[derive(Clone, Debug)]
pub struct Texcoord {
    is_on_seam: bool,
    s: u32,
    t: u32,
}

impl Texcoord {
    #[cfg(test)]
    pub(crate) fn new(is_on_seam: bool, s: u32, t: u32) -> Self {
        Self { is_on_seam, s, t }
    }

    pub fn is_on_seam(&self) -> bool {
        self.is_on_seam
    }

    pub fn s(&self) -> u32 {
        self.s
    }

    pub fn t(&self) -> u32 {
        self.t
    }

    pub fn to_bevy(&self, size: UVec2, faces_front: bool) -> Vec2 {
        let s = if !faces_front && self.is_on_seam() {
            (self.s() + size.x / 2) as f32 + 0.5
        } else {
            self.s() as f32 + 0.5
        } / size.x as f32;
        let t = (self.t() as f32 + 0.5) / size.y as f32;

        Vec2::new(s, t)
    }
}

#[derive(Clone, Debug)]
pub struct TriFace {
    faces_front: bool,
    indices: [u32; 3],
}

impl TriFace {
    #[cfg(test)]
    pub(crate) fn new(faces_front: bool, indices: [u32; 3]) -> Self {
        Self { faces_front, indices }
    }

    pub fn faces_front(&self) -> bool {
        self.faces_front
    }

    pub fn indices(&self) -> &[u32; 3] {
        &self.indices
    }
}

#[derive(Clone, Debug)]
pub struct Mesh {
    name: String,
    min: Vec3,
    max: Vec3,
    vertices: Vec<Vec3>,
}

impl Mesh {
    #[cfg(test)]
    pub(crate) fn new(name: &str, vertices: Vec<Vec3>) -> Self {
        Self { name: name.to_owned(), min: Vec3::ZERO, max: Vec3::splat(255.), vertices }
    }

    /// Returns the name of this keyframe.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the minimum extent of this keyframe relative to the model origin.
    pub fn min(&self) -> Vec3 {
        self.min
    }

    /// Returns the minimum extent of this keyframe relative to the model origin.
    pub fn max(&self) -> Vec3 {
        self.max
    }

    /// Returns the vertices defining this keyframe.
    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }
}

#[derive(Clone, Debug)]
pub struct AnimatedMeshFrame {
    name: String,
    min: Vec3,
    max: Vec3,
    duration: Duration,
    vertices: Vec<Vec3>,
}

impl From<AnimatedMeshFrame> for Mesh {
    fn from(value: AnimatedMeshFrame) -> Self {
        Self { name: value.name, min: value.min, max: value.max, vertices: value.vertices }
    }
}

impl AnimatedMeshFrame {
    /// Returns the name of this subframe.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the minimum extent of this keyframe relative to the model origin.
    pub fn min(&self) -> Vec3 {
        self.min
    }

    /// Returns the minimum extent of this keyframe relative to the model origin.
    pub fn max(&self) -> Vec3 {
        self.max
    }

    /// Returns the duration of this subframe.
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the vertices defining this subframe.
    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }
}

#[derive(Clone, Debug)]
pub struct AnimatedMesh {
    min: Vec3,
    max: Vec3,
    frames: Vec<AnimatedMeshFrame>,
}

impl AnimatedMesh {
    #[cfg(test)]
    pub(crate) fn new(frames: Vec<(Duration, Vec<Vec3>)>) -> Self {
        Self {
            min: Vec3::ZERO,
            max: Vec3::splat(255.),
            frames: frames
                .into_iter()
                .enumerate()
                .map(|(i, (duration, vertices))| AnimatedMeshFrame {
                    name: format!("pose{i}"),
                    min: Vec3::ZERO,
                    max: Vec3::splat(255.),
                    duration,
                    vertices,
                })
                .collect(),
        }
    }

    /// Returns the minimum extent of all subframes in this keyframe relative to the model origin.
    pub fn min(&self) -> Vec3 {
        self.min
    }

    /// Returns the maximum extent of all subframes in this keyframe relative to the model origin.
    pub fn max(&self) -> Vec3 {
        self.max
    }

    /// Returns the subframes of this keyframe.
    pub fn frames(&self) -> &[AnimatedMeshFrame] {
        &self.frames
    }
}

#[derive(Clone, Debug)]
pub enum Animation {
    Static(Mesh),
    Animated(AnimatedMesh),
}

#[derive(Debug, Clone)]
pub struct RawMdl {
    radius: f32,
    scale: Vec3,
    scale_origin: Vec3,
    texture_width: u32,
    texture_height: u32,
    textures: Vec<Texture>,
    texcoords: Vec<Texcoord>,
    tris: Vec<TriFace>,
    animations: Vec<Animation>,
    flags: ModelFlags,
}

impl RawMdl {
    // See https://github.com/id-Software/Quake/blob/master/WinQuake/r_alias.c#L337-L407
    pub fn transform(&self) -> Transform {
        // TODO: For some reason this seems to rotate models 180 degrees instead of flipping them as we might
        // expect. Inverting X seems to do nothing, only inverting Y. This makes e.g. ogres left-handed instead
        // of right, but at least makes them face the correct direction.
        const MODEL_FUDGE_SCALE: Vec3 = Vec3::new(1., -1., 1.);

        Transform::from_translation(MODEL_FUDGE_SCALE * self.scale_origin)
            .with_scale(MODEL_FUDGE_SCALE * self.scale)
    }

    pub fn scale_origin(&self) -> Vec3 {
        self.scale_origin
    }

    pub fn radius(&self) -> f32 {
        self.radius
    }

    pub fn texture_width(&self) -> u32 {
        self.texture_width
    }

    pub fn texture_height(&self) -> u32 {
        self.texture_height
    }

    pub fn textures(&self) -> &[Texture] {
        &self.textures
    }

    pub fn texcoords(&self) -> &[Texcoord] {
        &self.texcoords
    }

    pub fn polygons(&self) -> &[TriFace] {
        &self.tris
    }

    pub fn animations(&self) -> &[Animation] {
        &self.animations
    }

    pub fn flags(&self) -> ModelFlags {
        self.flags
    }
}

#[derive(Default)]
pub struct MdlResult {
    pub value: Option<RawMdl>,
    pub errors: Vec<MdlFileError>,
}

impl MdlResult {
    pub fn into_result(self) -> Result<RawMdl, MdlFileError> {
        self.into()
    }
}

impl From<MdlResult> for Result<RawMdl, MdlFileError> {
    fn from(value: MdlResult) -> Self {
        value.value.ok_or(value.errors.into_iter().next_back().unwrap_or(MdlFileError::Unknown))
    }
}

pub async fn load<R>(mut reader: &mut R) -> MdlResult
where
    R: bevy_asset::io::Reader + ?Sized,
{
    let mut reader = AsyncReadBytes::new(&mut reader);
    let mut error_set = Vec::<MdlFileError>::new();

    macro_rules! nonfatal {
        ($errval:expr) => {
            nonfatal!(error_set, $errval);
        };
        ($errors:expr, $errval:expr) => {
            $errors.push($errval.into());
        };
    }

    macro_rules! fatal {
        ($errval:expr) => {{
            nonfatal!($errval);
            return MdlResult { value: None, errors: error_set };
        }};
    }

    macro_rules! try_ {
        ($val:expr) => {
            match $val {
                Ok(val) => val,
                Err(e) => {
                    fatal!(e);
                }
            }
        };
    }

    // struct MdlHeader {
    //     magic: i32
    //     version: i32
    //     scale: [f32; 3]
    //     scale_origin: [f32; 3]
    //     radius: f32
    //     eye_position: [f32; 3]
    //     texture_count: i32,
    //     texture_width: i32,
    //     texture_height: i32,
    //     vertex_count: i32,
    //     poly_count: i32,
    //     keyframe_count: i32,
    //     sync_type: i32,
    //     flags_bits: i32,
    // }

    let magic = try_!(reader.read_i32::<LittleEndian>().await);
    if magic != MAGIC {
        fatal!(MdlFileError::InvalidMagicNumber { magic });
    }

    let version = try_!(reader.read_i32::<LittleEndian>().await);
    if version != VERSION {
        fatal!(MdlFileError::UnrecognizedVersion { version });
    }

    let scale: Vec3 = try_!(read_f32_3_async(&mut reader).await).into();
    let scale_origin: Vec3 = try_!(read_f32_3_async(&mut reader).await).into();
    let radius = try_!(reader.read_f32::<LittleEndian>().await);
    // TODO: Expose this
    let _eye_position: Vec3 = try_!(read_f32_3_async(&mut reader).await).into();
    let texture_count = try_!(reader.read_i32::<LittleEndian>().await);
    let texture_width = try_!(reader.read_i32::<LittleEndian>().await);
    if texture_width <= 0 {
        fatal!(MdlFileError::InvalidTextureWidth { width: texture_width });
    }
    let texture_height = try_!(reader.read_i32::<LittleEndian>().await);
    if texture_height <= 0 {
        fatal!(MdlFileError::InvalidTextureHeight { height: texture_height });
    }
    let vertex_count = try_!(reader.read_i32::<LittleEndian>().await);
    if vertex_count <= 0 {
        fatal!(MdlFileError::InvalidVertexCount { count: vertex_count });
    }
    let poly_count = try_!(reader.read_i32::<LittleEndian>().await);
    if poly_count <= 0 {
        fatal!(MdlFileError::InvalidPolygonCount { count: poly_count });
    }
    let keyframe_count = try_!(reader.read_i32::<LittleEndian>().await);
    if keyframe_count <= 0 {
        fatal!(MdlFileError::InvalidKeyframeCount { count: keyframe_count });
    }

    let _sync_type = SyncType::from_i32(try_!(reader.read_i32::<LittleEndian>().await));

    let mut flags_bits = try_!(reader.read_i32::<LittleEndian>().await);
    if flags_bits < 0 || flags_bits > u8::MAX as i32 {
        nonfatal!(MdlFileError::InvalidFlags { flags: flags_bits });
        flags_bits = flags_bits as u8 as i32;
    }
    let flags = match ModelFlags::from_bits(flags_bits as u8) {
        Some(flags) => flags,
        None => {
            nonfatal!(MdlFileError::InvalidFlags { flags: flags_bits });
            ModelFlags::from_bits_truncate(flags_bits as u8)
        }
    };

    // unused
    let _size = try_!(reader.read_i32::<LittleEndian>().await);

    #[cfg(debug_assertions)]
    if let Ok(reader) = reader.seekable() {
        use futures::AsyncSeekExt as _;
        const HEADER_SIZE: u64 = 84;

        assert_eq!(
            try_!(reader.stream_position().await),
            try_!(reader.seek(io::SeekFrom::Start(HEADER_SIZE)).await),
            "Misaligned read on MDL header"
        );
    }

    let textures = {
        let mut out = Vec::with_capacity(texture_count as usize);

        for _ in 0..texture_count {
            // TODO: add a TextureKind type
            let texture = match try_!(reader.read_i32::<LittleEndian>().await) {
                // Static
                0 => {
                    let mut indices: Vec<u8> =
                        Vec::with_capacity((texture_width * texture_height) as usize);
                    try_!(
                        (&mut *reader)
                            .take((texture_width * texture_height) as u64)
                            .read_to_end(&mut indices)
                            .await
                    );
                    Texture::Static(StaticTexture { indices })
                }

                // Animated
                1 => {
                    // TODO: sanity check this value
                    let texture_frame_count =
                        try_!(reader.read_i32::<LittleEndian>().await) as usize;

                    let mut intervals = Vec::with_capacity(texture_frame_count);
                    for _ in 0..texture_frame_count {
                        intervals.push(try_!(reader.read_f32::<LittleEndian>().await));
                    }
                    let durations = interval_durations(&intervals);

                    let mut frames = Vec::with_capacity(texture_frame_count);
                    for duration in durations {
                        let mut indices: Vec<u8> =
                            Vec::with_capacity((texture_width * texture_height) as usize);
                        try_!(
                            (&mut *reader)
                                .take((texture_width * texture_height) as u64)
                                .read_to_end(&mut indices)
                                .await
                        );
                        frames.push(AnimatedTextureFrame { duration, indices });
                    }

                    Texture::Animated(AnimatedTexture { frames })
                }

                k => {
                    fatal!(MdlFileError::InvalidTextureKind { kind: k });
                }
            };

            out.push(texture);
        }

        out
    };

    let texcoords = {
        let mut out = Vec::with_capacity(vertex_count as usize);

        for _ in 0..vertex_count {
            let is_on_seam = match try_!(reader.read_i32::<LittleEndian>().await) {
                0 => false,
                0x20 => true,
                x => {
                    nonfatal!(MdlFileError::InvalidSeamFlag { flag: x });
                    false
                }
            };

            let s = try_!(reader.read_i32::<LittleEndian>().await);
            let t = try_!(reader.read_i32::<LittleEndian>().await);
            let (s, t) = if s < 0 || t < 0 {
                nonfatal!(MdlFileError::InvalidTexcoord { texcoord: [s, t] });
                (0, 0)
            } else {
                (s as u32, t as u32)
            };

            out.push(Texcoord { is_on_seam, s, t });
        }

        out
    };

    let polygons = {
        let mut out = Vec::with_capacity(poly_count as usize);
        for _ in 0..poly_count {
            let faces_front = match try_!(reader.read_i32::<LittleEndian>().await) {
                0 => false,
                1 => true,
                // Some models in MALICE have this set to `9`, we report the error
                // and assume x != 0 means front-facing.
                x => {
                    nonfatal!(MdlFileError::InvalidFrontFacing { flag: x });
                    true
                }
            };

            let indices = [
                try_!(reader.read_i32::<LittleEndian>().await),
                try_!(reader.read_i32::<LittleEndian>().await),
                try_!(reader.read_i32::<LittleEndian>().await),
            ]
            .map(|v| v as u32);

            out.push(TriFace { faces_front, indices });
        }

        out
    };

    let keyframes = {
        let mut out = Vec::with_capacity(keyframe_count as usize);

        for _ in 0..keyframe_count {
            match try_!(reader.read_i32::<LittleEndian>().await) {
                0 => {
                    let min = try_!(read_vertex(&mut reader).await);
                    try_!(reader.read_u8().await); // discard vertex normal
                    let max = try_!(read_vertex(&mut reader).await);
                    try_!(reader.read_u8().await); // discard vertex normal

                    let name = {
                        let mut bytes: [u8; 16] = [0; 16];
                        try_!(reader.read_exact(&mut bytes).await);
                        let len = try_!(
                            bytes
                                .iter()
                                .position(|b| *b == 0)
                                .context(KeyframeNameTooLongSnafu { name: bytes })
                        );
                        try_!(String::from_utf8(bytes[0..(len + 1)].to_vec()))
                    };

                    log::debug!("Keyframe name: {}", name);

                    let mut vertices: Vec<Vec3> = Vec::with_capacity(vertex_count as usize);
                    for _ in 0..vertex_count {
                        vertices.push(try_!(read_vertex(&mut reader).await));
                        try_!(reader.read_u8().await); // discard vertex normal
                    }

                    out.push(Animation::Static(Mesh { name, min, max, vertices }));
                }

                1 => {
                    let subframe_count = match try_!(reader.read_i32::<LittleEndian>().await) {
                        s if s <= 0 => panic!("Invalid subframe count: {s}"),
                        s => s,
                    };

                    let abs_min = try_!(read_vertex(&mut reader).await);
                    try_!(reader.read_u8().await); // discard vertex normal
                    let abs_max = try_!(read_vertex(&mut reader).await);
                    try_!(reader.read_u8().await); // discard vertex normal

                    let mut intervals = Vec::new();
                    for _ in 0..subframe_count {
                        intervals.push(try_!(reader.read_f32::<LittleEndian>().await));
                    }
                    let durations = interval_durations(&intervals);

                    let mut subframes = Vec::new();
                    for subframe_id in 0..subframe_count {
                        let min = try_!(read_vertex(&mut reader).await);
                        try_!(reader.read_u8().await); // discard vertex normal
                        let max = try_!(read_vertex(&mut reader).await);
                        try_!(reader.read_u8().await); // discard vertex normal

                        let name = {
                            let mut bytes: [u8; 16] = [0; 16];
                            try_!(reader.read_exact(&mut bytes).await);
                            let len = try_!(
                                bytes
                                    .iter()
                                    .position(|b| *b == 0)
                                    .context(KeyframeNameTooLongSnafu { name: bytes })
                            );
                            try_!(String::from_utf8(bytes[0..(len + 1)].to_vec()))
                        };

                        log::debug!("Frame name: {}", name);

                        let mut vertices: Vec<Vec3> = Vec::with_capacity(vertex_count as usize);
                        for _ in 0..vertex_count {
                            vertices.push(try_!(read_vertex(&mut reader).await));
                            try_!(reader.read_u8().await); // discard vertex normal
                        }

                        subframes.push(AnimatedMeshFrame {
                            min,
                            max,
                            name,
                            duration: durations[subframe_id as usize],
                            vertices,
                        })
                    }

                    if subframe_count == 1 {
                        // Remove any possible jank from, for example, duration being set incorrectly.
                        out.push(Animation::Static(subframes.into_iter().next().unwrap().into()));
                    } else {
                        out.push(Animation::Animated(AnimatedMesh {
                            min: abs_min,
                            max: abs_max,
                            frames: subframes,
                        }));
                    }
                }

                x => panic!("Bad frame kind value: {x}"),
            }
        }

        out
    };

    // TODO: Not possible to seek bevy asset data streams
    // if try_!(reader.stream_position()) != try_!(reader.seek(SeekFrom::End(0))) {
    //     nonfatal!(MdlFileError::Misaligned);
    // }

    MdlResult {
        value: Some(RawMdl {
            scale,
            scale_origin,
            radius,
            texture_width: texture_width as u32,
            texture_height: texture_height as u32,
            textures,
            texcoords,
            tris: polygons,
            animations: keyframes,
            flags,
        }),
        errors: error_set,
    }
}

/// Converts the intervals of a frame or skin group into the duration of each frame.
///
/// MDL group intervals are cumulative: each one is the time at which that frame *ends*, measured
/// from the start of the group (see `R_GetAliasFrame` in id's `r_alias.c`). An interval that
/// doesn't increase gives its frame no time at all, as with id's lookup, which skips it.
fn interval_durations(intervals: &[f32]) -> Vec<Duration> {
    // Subtract `Duration`s rather than `f32`s, so that e.g. `0.3 - 0.2` is exactly 100ms.
    let mut start = Duration::ZERO;
    intervals
        .iter()
        .map(|&end| {
            let end = seismon_utils::duration_from_f32(end.max(0.));
            let duration = end.saturating_sub(start);
            start = start.max(end);
            duration
        })
        .collect()
}

async fn read_vertex<R>(reader: &mut AsyncReadBytes<'_, R>) -> Result<Vec3, io::Error>
where
    R: AsyncReadExt + Unpin,
{
    Ok(Vec3::new(
        reader.read_u8().await? as f32,
        reader.read_u8().await? as f32,
        reader.read_u8().await? as f32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_intervals_are_cumulative() {
        let ms = |ms: &[u64]| ms.iter().map(|&ms| Duration::from_millis(ms)).collect::<Vec<_>>();
        let durations = |intervals: &[f32]| {
            interval_durations(intervals).iter().map(|d| d.as_millis() as u64).collect::<Vec<_>>()
        };

        // As in id1's `progs/flame2.mdl`.
        assert_eq!(durations(&[0.1, 0.2, 0.3, 0.4]), [100, 100, 100, 100]);
        assert_eq!(interval_durations(&[0.25, 0.5, 1.5]), ms(&[250, 250, 1000]));
        // A non-increasing interval gives its frame no time.
        assert_eq!(durations(&[0.5, 0.25, 1.0]), [500, 0, 500]);
    }
}

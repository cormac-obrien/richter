use std::{
    borrow::Cow,
    fmt,
    io::{self, BufReader, Cursor, SeekFrom},
    iter,
};

use bevy::{
    asset::{
        AssetLoader, AssetPath, AsyncReadExt as _, LoadContext, LoadedAsset, RenderAssetUsages,
    },
    platform::collections::HashMap,
    prelude::*,
};
use futures::{AsyncRead, AsyncSeekExt};
use futures_byteorder::{AsyncReadBytes, LittleEndian};
use num::FromPrimitive as _;
use num_derive::FromPrimitive;
use seismon_utils::QString;
use serde::{Deserialize, Serialize};
use snafu::Snafu;
use wgpu::{Extent3d, TextureDimension};

// see definition of lumpinfo_t:
// https://github.com/id-Software/Quake/blob/master/WinQuake/wad.h#L54-L63
const WAD_MAGIC: u32 = 'W' as u32 | ('A' as u32) << 8 | ('D' as u32) << 16 | ('2' as u32) << 24;

#[derive(Debug)]
pub struct WadError {
    kind: WadErrorKind,
    source: Option<io::Error>,
}

impl WadError {
    pub fn kind(&self) -> WadErrorKind {
        self.kind
    }
}

impl From<WadErrorKind> for WadError {
    fn from(kind: WadErrorKind) -> Self {
        WadError { kind, source: None }
    }
}

impl From<io::Error> for WadError {
    fn from(io_error: io::Error) -> Self {
        let kind = match io_error.kind() {
            io::ErrorKind::UnexpectedEof => WadErrorKind::UnexpectedEof,
            _ => WadErrorKind::Io,
        };
        WadError { kind, source: Some(io_error) }
    }
}

impl fmt::Display for WadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.kind, f)
    }
}

impl std::error::Error for WadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e as _)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, Snafu)]
pub enum WadErrorKind {
    #[snafu(display("Invalid magic number"))]
    InvalidMagicNumber,
    #[snafu(display("I/O error"))]
    Io,
    #[snafu(display("No such file in WAD"))]
    NoSuchFile,
    #[snafu(display("Failed to load QPic"))]
    QPicNotLoaded,
    #[snafu(display("Unexpected end of data"))]
    UnexpectedEof,
}

#[derive(Debug, Default, Reflect)]
#[non_exhaustive]
pub struct PaletteLoader {}

impl AssetLoader for PaletteLoader {
    type Asset = Palette;
    type Settings = ();
    type Error = std::io::Error;

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        _settings: &Self::Settings,
        _load_context: &mut bevy::asset::LoadContext,
    ) -> impl bevy::tasks::ConditionalSendFuture<Output = std::result::Result<Self::Asset, Self::Error>>
    {
        Palette::load(reader)
    }

    fn extensions(&self) -> &[&str] {
        &["lmp"]
    }
}

#[derive(Asset, Reflect)]
pub struct Palette {
    pub rgb: [[u8; 3]; 256],
}

impl Palette {
    pub async fn load(reader: &mut dyn bevy::asset::io::Reader) -> Result<Palette, std::io::Error> {
        let mut rgb = [[0u8; 3]; 256];

        reader.read_exact(rgb.as_flattened_mut()).await?;

        Ok(Palette { rgb })
    }

    // TODO: this will not render console characters correctly, as they use index 0 (black) to
    // indicate transparency.
    /// Translates a set of indices into a list of RGBA values and a list of fullbright
    /// values.
    pub fn translate(&self, indices: &[u8], transparent_color: Option<u8>) -> Vec<u8> {
        indices
            .iter()
            .copied()
            .flat_map(|i| {
                if Some(i) == transparent_color {
                    [0; 4]
                } else {
                    let [r, g, b] = self.rgb[i as usize];
                    [r, g, b, 0xff]
                }
            })
            .collect()
    }
}

#[derive(Asset, Reflect)]
pub struct QPic {
    width: u32,
    height: u32,
    indices: Vec<u8>,
}

#[derive(Debug, Default, Reflect)]
#[non_exhaustive]
pub struct QPicLoader {}

#[derive(Debug, Reflect, Serialize, Deserialize)]
pub struct QPicLoaderSettings {
    pub palette_path: AssetPath<'static>,
    pub size: Option<UVec2>,
    pub transparent_color: Option<u8>,
}

pub const DEFAULT_PALETTE_PATH: &str = "gfx/palette.lmp";

impl Default for QPicLoaderSettings {
    fn default() -> Self {
        Self {
            palette_path: DEFAULT_PALETTE_PATH.into(),
            size: None,
            transparent_color: Some(0xff),
        }
    }
}

async fn load_qpic_as_image<R>(
    reader: &mut R,
    settings: &QPicLoaderSettings,
    load_context: &mut LoadContext<'_>,
) -> Result<Image, std::io::Error>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let palette: LoadedAsset<Palette> = load_context
        .load_builder()
        .load_value(&settings.palette_path)
        .await
        .map_err(std::io::Error::other)?;

    let qpic = QPic::load(reader, settings.size).await?;

    let data = palette.get().translate(qpic.indices(), settings.transparent_color);

    Ok(Image::new(
        Extent3d { width: qpic.width(), height: qpic.height(), depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    ))
}

impl AssetLoader for QPicLoader {
    type Asset = Image;
    type Settings = QPicLoaderSettings;
    type Error = std::io::Error;

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        settings: &Self::Settings,
        load_context: &mut LoadContext,
    ) -> impl bevy::tasks::ConditionalSendFuture<Output = std::result::Result<Self::Asset, Self::Error>>
    {
        load_qpic_as_image(reader, settings, load_context)
    }

    fn extensions(&self) -> &[&str] {
        &["lmp"]
    }
}

impl QPic {
    pub async fn load<R>(mut reader: &mut R, size: Option<UVec2>) -> Result<QPic, std::io::Error>
    where
        R: AsyncRead + Unpin + ?Sized,
    {
        let mut reader = AsyncReadBytes::new(&mut reader);

        let [width, height] = match size {
            Some(size) => size.into(),
            None => {
                [reader.read_u32::<LittleEndian>().await?, reader.read_u32::<LittleEndian>().await?]
            }
        };

        let mut indices = Vec::new();
        (*reader).take((width * height) as u64).read_to_end(&mut indices).await?;

        indices.extend(iter::repeat_n(0xFF, (width * height) as usize - indices.len()));

        Ok(QPic { width, height, indices })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn indices(&self) -> &[u8] {
        &self.indices
    }
}

#[derive(Debug, Default, Reflect)]
#[non_exhaustive]
pub struct QPicWadLoader {}

#[derive(Debug, Reflect, Serialize, Deserialize)]
pub struct QPicWadLoaderSettings {
    pub palette_path: AssetPath<'static>,
    pub transparent_color: Option<u8>,
}

impl Default for QPicWadLoaderSettings {
    fn default() -> Self {
        let default_qpic_loader_settings = QPicLoaderSettings::default();

        Self {
            palette_path: default_qpic_loader_settings.palette_path,
            transparent_color: default_qpic_loader_settings.transparent_color,
        }
    }
}

#[derive(Debug, Default, Reflect)]
#[non_exhaustive]
pub struct WadLoader {}

#[derive(Debug, Reflect, Serialize, Deserialize)]
pub struct WadLoaderSettings {
    pub conchars_name: Cow<'static, str>,
    pub palette_path: AssetPath<'static>,
}

impl Default for WadLoaderSettings {
    fn default() -> Self {
        Self { conchars_name: "CONCHARS".into(), palette_path: DEFAULT_PALETTE_PATH.into() }
    }
}

/// `CONCHARS` is headerless 128×128 data. This may be incorrect for mods using conchars with a
/// different resolution.
const CONCHARS_SIZE: u32 = 128;

/// Size of a miptex header: `name[16]`, `width`, `height`, `offsets[4]`.
const MIPTEX_HEADER_SIZE: u32 = 16 + 4 + 4 + 4 * 4;

impl AssetLoader for WadLoader {
    type Asset = Wad;
    type Settings = WadLoaderSettings;
    type Error = anyhow::Error;

    fn load(
        &self,
        reader: &mut dyn bevy::asset::io::Reader,
        settings: &Self::Settings,
        load_context: &mut LoadContext,
    ) -> impl bevy::tasks::ConditionalSendFuture<Output = std::result::Result<Self::Asset, Self::Error>>
    {
        async move {
            let mut root_reader = reader.seekable()?;
            let mut reader = AsyncReadBytes::new(&mut root_reader);

            let magic = reader.read_u32::<LittleEndian>().await?;
            if magic != WAD_MAGIC {
                return Err(WadErrorKind::InvalidMagicNumber.into());
            }

            let lump_count = reader.read_u32::<LittleEndian>().await?;
            let lumpinfo_ofs = reader.read_u32::<LittleEndian>().await?;

            root_reader.seek(SeekFrom::Start(lumpinfo_ofs as u64)).await?;

            let mut reader = AsyncReadBytes::new(&mut root_reader);

            let mut file_infos = Vec::<LumpHeader>::with_capacity(lump_count as usize);

            for _ in 0..lump_count {
                file_infos.push(LumpHeader::read(&mut reader).await?);
            }

            let mut files = HashMap::<String, WadFile>::with_capacity(lump_count as usize);

            for info in file_infos {
                let name = info.name.to_str().into_owned();

                let kind = LumpKind::classify(
                    &name,
                    info.type_,
                    info.compression,
                    &settings.conchars_name,
                );

                let qpic_settings = match kind {
                    LumpKind::Unknown(reason) => {
                        match reason {
                            UnknownLump::Unhandled => {
                                debug!("Skipping lump {name:?} of type {} in WAD", info.type_)
                            }
                            reason => warn!("Skipping lump {name:?} in WAD: {reason}"),
                        }
                        files.insert(name, WadFile::Unknown);
                        continue;
                    }
                    LumpKind::QPic => QPicLoaderSettings {
                        palette_path: settings.palette_path.clone(),
                        ..Default::default()
                    },
                    LumpKind::Conchars => QPicLoaderSettings {
                        palette_path: settings.palette_path.clone(),
                        size: Some(UVec2::splat(CONCHARS_SIZE)),
                        transparent_color: Some(0x00),
                    },
                    LumpKind::Miptex => QPicLoaderSettings {
                        palette_path: settings.palette_path.clone(),
                        // Filled in from the miptex header below.
                        size: None,
                        // Quake only treats index 255 as transparent in `{` (fence) textures.
                        transparent_color: name.starts_with('{').then_some(0xff),
                    },
                };

                root_reader.seek(SeekFrom::Start(info.offset as u64)).await?;
                let mut reader = root_reader.take(info.size_on_disk as u64);

                let qpic_settings = if kind == LumpKind::Miptex {
                    match read_miptex_header(&mut reader, info.size_on_disk).await {
                        Ok(size) => QPicLoaderSettings { size: Some(size), ..qpic_settings },
                        Err(e) => {
                            warn!("Skipping lump {name:?} in WAD: invalid miptex: {e}");
                            files.insert(name, WadFile::Unknown);
                            continue;
                        }
                    }
                } else {
                    qpic_settings
                };

                let image = load_qpic_as_image(&mut reader, &qpic_settings, load_context).await?;
                let handle = load_context.add_labeled_asset(name.clone(), image);

                files.insert(name, WadFile::Image(handle));
            }

            Ok(Wad { files })
        }
    }

    fn extensions(&self) -> &[&str] {
        &["wad"]
    }
}

#[derive(Reflect, Clone, Debug)]
enum WadFile {
    Palette(Handle<Palette>),
    Image(Handle<Image>),
    // TODO: Should we store the bytes in this case? Seems like a waste of memory
    Unknown,
}

#[derive(Asset, Reflect, Debug)]
pub struct Wad {
    files: HashMap<String, WadFile>,
}

#[derive(Debug)]
struct LumpHeader {
    offset: u32,
    size_on_disk: u32,
    #[expect(dead_code, reason = "For `Debug`")]
    size: u32,
    /// Raw type byte. Not every WAD in the wild sticks to the types in Quake's `wad.h` (e.g.
    /// Quake Brutalist Jam 3 marks `CONCHARS` as 69 instead of 68), so this is interpreted by
    /// [`LumpKind`].
    type_: u8,
    /// Raw compression byte, see [`WadCompression`].
    compression: u8,
    #[expect(dead_code, reason = "For `Debug`")]
    pad: u16,
    name: QString,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, FromPrimitive)]
enum WadCompression {
    None = 0,
    LZ2 = 1,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, FromPrimitive)]
enum WadFiletype {
    None = 0,
    Label = 1,
    /// Quake has the same value for both `TYP_LUMPY` and `TYP_PALETTE`
    PaletteOrLumpy = 64,
    QTex = 65,
    QPic = 66,
    Sound = 67,
    Miptex = 68,
}

/// How a lump in a WAD gets decoded.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum LumpKind {
    /// A `qpic_t`: width and height followed by palette indices.
    QPic,
    /// The console character sheet: headerless 128×128 palette indices.
    Conchars,
    /// A `miptex_t`: a header followed by 4 mip levels of palette indices.
    Miptex,
    /// A lump that isn't loaded.
    Unknown(UnknownLump),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Snafu)]
enum UnknownLump {
    /// A type Quake defines, but which we don't load (e.g. sounds or labels).
    #[snafu(display("unhandled lump type"))]
    Unhandled,
    /// A type that isn't in Quake's `wad.h`.
    #[snafu(display("unrecognised lump type {type_}"))]
    UnrecognisedType { type_: u8 },
    /// Compressed lumps aren't supported.
    #[snafu(display("unsupported compression {compression}"))]
    UnsupportedCompression { compression: u8 },
}

impl LumpKind {
    fn classify(name: &str, type_: u8, compression: u8, conchars_name: &str) -> Self {
        if WadCompression::from_u8(compression) != Some(WadCompression::None) {
            return Self::Unknown(UnknownLump::UnsupportedCompression { compression });
        }

        // Quake looks `CONCHARS` up by name and never checks the lump type. id1 marks it as a
        // miptex, even though it has no miptex header, and other WADs use non-standard types.
        if name.eq_ignore_ascii_case(conchars_name) {
            return Self::Conchars;
        }

        match WadFiletype::from_u8(type_) {
            Some(WadFiletype::QPic) => Self::QPic,
            Some(WadFiletype::Miptex) => Self::Miptex,
            Some(_) => Self::Unknown(UnknownLump::Unhandled),
            None => Self::Unknown(UnknownLump::UnrecognisedType { type_ }),
        }
    }
}

#[derive(Debug, Snafu)]
enum MiptexError {
    #[snafu(display("invalid size {width}x{height}"))]
    InvalidSize { width: u32, height: u32 },
    #[snafu(display("mip 0 at offset {offset} doesn't fit in a lump of {lump_size} bytes"))]
    InvalidOffset { offset: u32, lump_size: u32 },
    #[snafu(transparent)]
    Io { source: io::Error },
}

/// Reads a `miptex_t` header and skips to the pixel data for mip 0, returning its size.
async fn read_miptex_header<R>(reader: &mut R, lump_size: u32) -> Result<UVec2, MiptexError>
where
    R: AsyncRead + Unpin,
{
    let mut bytes = AsyncReadBytes::new(&mut *reader);

    let mut name = [0u8; 16];
    bytes.read_exact(&mut name).await?;
    let width = bytes.read_u32::<LittleEndian>().await?;
    let height = bytes.read_u32::<LittleEndian>().await?;
    let mut offsets = [0u32; 4];
    for offset in &mut offsets {
        *offset = bytes.read_u32::<LittleEndian>().await?;
    }

    // Quake's dimensions must be multiples of 16 for the mips, but tools don't always respect
    // that and we only read mip 0, so only reject sizes that are _definitely_ wrong.
    if width == 0 || height == 0 {
        return Err(MiptexError::InvalidSize { width, height });
    }

    let offset = offsets[0];
    let mip0_end = offset as u64 + width as u64 * height as u64;
    if offset < MIPTEX_HEADER_SIZE || mip0_end > lump_size as u64 {
        // Check the size first, so absurd dimensions get the more useful error.
        if width as u64 * height as u64 > lump_size as u64 {
            return Err(MiptexError::InvalidSize { width, height });
        }
        return Err(MiptexError::InvalidOffset { offset, lump_size });
    }

    let skip = (offset - MIPTEX_HEADER_SIZE) as u64;
    futures::io::copy(&mut (&mut *reader).take(skip), &mut futures::io::sink()).await?;

    Ok(UVec2::new(width, height))
}

impl LumpHeader {
    pub async fn read<R>(reader: &mut AsyncReadBytes<'_, R>) -> anyhow::Result<Self>
    where
        R: AsyncRead + Unpin,
    {
        // TODO sanity check these values
        let offset = reader.read_u32::<LittleEndian>().await?;
        let size_on_disk = reader.read_u32::<LittleEndian>().await?;
        let size = reader.read_u32::<LittleEndian>().await?;
        let type_ = reader.read_u8().await?;
        let compression = reader.read_u8().await?;
        let pad = reader.read_u16::<LittleEndian>().await?;

        let mut name_bytes = [0u8; 16];
        reader.read_exact(&mut name_bytes).await?;
        let name = seismon_utils::read_cstring(&mut BufReader::new(Cursor::new(name_bytes)))?;

        Ok(Self { offset, size_on_disk, size, type_, compression, pad, name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures::executor::block_on;

    #[test]
    fn classify_conchars_by_name() {
        for type_ in [0, 68, 69] {
            assert_eq!(LumpKind::classify("CONCHARS", type_, 0, "CONCHARS"), LumpKind::Conchars);
        }
        assert_eq!(LumpKind::classify("conchars", 68, 0, "CONCHARS"), LumpKind::Conchars);
    }

    #[test]
    fn classify_types() {
        assert_eq!(LumpKind::classify("NUM_0", 66, 0, "CONCHARS"), LumpKind::QPic);
        assert_eq!(LumpKind::classify("foo", 68, 0, "CONCHARS"), LumpKind::Miptex);
        assert_eq!(
            LumpKind::classify("foo", 67, 0, "CONCHARS"),
            LumpKind::Unknown(UnknownLump::Unhandled)
        );
        assert_eq!(
            LumpKind::classify("foo", 200, 0, "CONCHARS"),
            LumpKind::Unknown(UnknownLump::UnrecognisedType { type_: 200 })
        );
    }

    #[test]
    fn classify_compressed() {
        for compression in [1, 7] {
            assert_eq!(
                LumpKind::classify("CONCHARS", 68, compression, "CONCHARS"),
                LumpKind::Unknown(UnknownLump::UnsupportedCompression { compression })
            );
        }
    }

    fn miptex(width: u32, height: u32, offset: u32, data_len: usize) -> Vec<u8> {
        let mut out = vec![0u8; 16];
        out[..3].copy_from_slice(b"foo");
        for v in [width, height, offset, 0, 0, 0] {
            out.extend(v.to_le_bytes());
        }
        out.resize(offset.max(MIPTEX_HEADER_SIZE) as usize, 0xaa);
        out.extend((0..data_len).map(|i| i as u8));
        out
    }

    fn read(data: &[u8]) -> (Result<UVec2, MiptexError>, Vec<u8>) {
        let mut reader = futures::io::Cursor::new(data);
        let size = block_on(read_miptex_header(&mut reader, data.len() as u32));
        let mut rest = Vec::new();
        block_on(reader.read_to_end(&mut rest)).unwrap();
        (size, rest)
    }

    #[test]
    fn miptex_header() {
        let data = miptex(16, 8, MIPTEX_HEADER_SIZE, 16 * 8);
        let (size, rest) = read(&data);
        assert_eq!(size.unwrap(), UVec2::new(16, 8));
        assert_eq!(rest[..4], [0, 1, 2, 3]);
    }

    #[test]
    fn miptex_header_skips_to_offset() {
        let data = miptex(16, 8, MIPTEX_HEADER_SIZE + 8, 16 * 8);
        let (size, rest) = read(&data);
        assert_eq!(size.unwrap(), UVec2::new(16, 8));
        assert_eq!(rest[..4], [0, 1, 2, 3]);
    }

    #[test]
    fn miptex_header_rejects_bad_size() {
        let data = miptex(0, 8, MIPTEX_HEADER_SIZE, 64);
        assert!(matches!(read(&data).0, Err(MiptexError::InvalidSize { .. })));

        let data = miptex(u32::MAX, u32::MAX, MIPTEX_HEADER_SIZE, 64);
        assert!(matches!(read(&data).0, Err(MiptexError::InvalidSize { .. })));
    }

    #[test]
    fn miptex_header_rejects_bad_offset() {
        let data = miptex(8, 8, 8, 64);
        assert!(matches!(read(&data).0, Err(MiptexError::InvalidOffset { .. })));

        let data = miptex(8, 8, MIPTEX_HEADER_SIZE + 1, 63);
        assert!(matches!(read(&data).0, Err(MiptexError::InvalidOffset { .. })));
    }
}

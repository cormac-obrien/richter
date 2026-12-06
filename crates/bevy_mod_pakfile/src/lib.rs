//! # `bevy_mod_pakfile`
//!
//! Enables using `.pak` files as asset sources. Currently quite limited in functionality,
//! based on the needs of the [`seismon`](https://github.com/eira-fransham/seismon) engine.
//!
//! See the documentation of [`PakfilePlugin`] for usage.
//!
//! ## Directory listings
//!
//! Bevy's `AssetServer` can't tell you what's in a directory or when files were changed. To fill
//! that gap, reading `<dir>/meta.json` (see [`DIRECTORY_LISTING`]) from a game directory on disk
//! returns a [`DirectoryListing`] of `<dir>`, serialized as JSON, unless a real file exists at that
//! path. This file doesn't exist on disk. Listings are only made for directories added with
//! [`PakfilePlugin::push_path`], and don't include the contents of pakfiles.
//!
//! If the uppermost directory is writable (see [`PakfilePlugin`]), listings are only of that
//! directory, never of the ones below it: they are for finding the files that were written there
//! (e.g. a mod's saves, not the base game's). A directory that doesn't exist there yet is listed as
//! empty.

#![deny(missing_docs)]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use bevy_app::Plugin;
use bevy_asset::{
    AssetApp,
    io::{
        AssetReader, AssetReaderError, AssetSourceBuilder, AssetSourceId, ErasedAssetReader,
        ErasedAssetWriter, PathStream, Reader, VecReader,
        file::{FileAssetReader, FileAssetWriter},
    },
};
use bevy_log as log;
use futures::StreamExt as _;
use hashbrown::HashSet;
pub use pak::{Pak, PakError};
use serde::{Deserialize, Serialize};
use tokio::sync::SetOnce;

mod pak;

/// The file name which, read from any directory, gives a [`DirectoryListing`] of that directory as
/// JSON. See the [crate documentation](crate#directory-listings).
pub const DIRECTORY_LISTING: &str = "meta.json";

/// The files in a directory, as returned when reading [`DIRECTORY_LISTING`] from it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryListing {
    /// The files (not subdirectories) in the directory, in no particular order.
    pub files: Vec<ListedFile>,
}

/// A file in a [`DirectoryListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedFile {
    /// The file name, without the directory.
    pub name: String,
    /// When the file was last modified, in seconds since the Unix epoch.
    pub modified: u64,
}

/// Lists the directory `dir` (an absolute path).
fn list_directory(dir: &Path) -> std::io::Result<DirectoryListing> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .unwrap_or_default()
            .as_secs();
        files.push(ListedFile { name, modified });
    }

    Ok(DirectoryListing { files })
}

/// The directory that `path` (relative to `root`) is a [`DIRECTORY_LISTING`] in, or `None` if
/// `path` isn't a listing (because it has another name, or a real file is there).
fn listed_directory(root: &Path, path: &Path) -> Option<PathBuf> {
    if path.file_name()? != DIRECTORY_LISTING {
        return None;
    }

    let full_path = root.join(path);
    if full_path.exists() {
        return None;
    }
    full_path.parent().map(Path::to_owned)
}

/// The JSON listing of `dir`, which is empty if `dir` doesn't exist.
fn listing_json(dir: &Path) -> Result<Vec<u8>, AssetReaderError> {
    let listing = if dir.is_dir() {
        list_directory(dir).map_err(|e| AssetReaderError::Io(Arc::new(e)))?
    } else {
        DirectoryListing::default()
    };
    Ok(serde_json::to_vec(&listing).expect("Listings are always serializable"))
}

/// The JSON listing of the directory that `path` (relative to `root`) is a [`DIRECTORY_LISTING`]
/// in, or `None` if `path` isn't a listing (because it has another name, a real file is there, or
/// its directory doesn't exist).
fn read_listing(root: &Path, path: &Path) -> Option<Result<Vec<u8>, AssetReaderError>> {
    let dir = listed_directory(root, path)?;
    dir.is_dir().then(|| listing_json(&dir))
}

/// Like [`read_listing`], but for the uppermost, writable directory: a directory that doesn't exist
/// yet is listed as empty, rather than left to the directories below.
fn read_writable_listing(root: &Path, path: &Path) -> Option<Result<Vec<u8>, AssetReaderError>> {
    listed_directory(root, path).map(|dir| listing_json(&dir))
}

enum PakSource {
    Any(Arc<dyn ErasedAssetReader>),
    #[cfg(not(target_arch = "wasm32"))]
    File(FileAssetReader),
}

impl Clone for PakSource {
    fn clone(&self) -> Self {
        match self {
            Self::Any(erased) => Self::Any(erased.clone()),
            Self::File(file) => Self::File(FileAssetReader::new(file.root_path())),
        }
    }
}

impl PakSource {
    async fn load_pak(&self, file: &Path) -> Result<Pak, AssetReaderError> {
        match self {
            Self::Any(reader) => {
                let mut reader = reader.read(file).await?;

                let mut out = Vec::new();

                reader.read_to_end(&mut out).await?;

                let bytes = out.into_boxed_slice();

                Ok(Pak::from_backing(file.display(), bytes)?)
            }

            Self::File(reader) => {
                let full_path = reader.root_path().join(file);

                // Safety: The file is only ever accessed as a blob of bytes, so the potential for
                // unsoundness is low, but since it means data can change behind a
                // `&` reference it is technically unsound to open a memmap for any
                // purpose.
                //
                // TODO: Investigate the performance of copying and then unlinking the .pak in order
                // to make the data we access inaccessible to other processes.
                let mmap = unsafe { memmap2::Mmap::map(&std::fs::File::open(full_path)?)? };

                Ok(Pak::from_backing(file.display(), mmap)?)
            }
        }
    }
}

impl AssetReader for PakSource {
    fn read<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl bevy_asset::io::AssetReaderFuture<Value: Reader + 'a> {
        match self {
            Self::Any(reader) => reader.read(path),
            Self::File(reader) => match read_listing(reader.root_path(), path) {
                Some(listing) => Box::pin(async move {
                    Ok(Box::new(VecReader::new(listing?)) as Box<dyn Reader + 'a>)
                }),
                None => ErasedAssetReader::read(reader, path),
            },
        }
    }

    fn read_meta<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl bevy_asset::io::AssetReaderFuture<Value: Reader + 'a> {
        match self {
            Self::Any(reader) => reader.read_meta(path),
            Self::File(reader) => ErasedAssetReader::read_meta(reader, path),
        }
    }

    fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl bevy_tasks::ConditionalSendFuture<Output = Result<Box<PathStream>, AssetReaderError>>
    {
        match self {
            Self::Any(reader) => reader.read_directory(path),
            Self::File(reader) => ErasedAssetReader::read_directory(reader, path),
        }
    }

    fn is_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl bevy_tasks::ConditionalSendFuture<Output = Result<bool, AssetReaderError>> {
        match self {
            Self::Any(reader) => reader.is_directory(path),
            Self::File(reader) => ErasedAssetReader::is_directory(reader, path),
        }
    }
}

impl From<PathBuf> for PakSource {
    #[cfg(not(target_arch = "wasm32"))]
    fn from(value: PathBuf) -> Self {
        Self::File(FileAssetReader::new(value))
    }

    #[cfg(target_arch = "wasm32")]
    fn from(value: PathBuf) -> Self {
        Self::Any(AssetSource::get_default_reader(value.to_string())())
    }
}

impl From<Arc<dyn ErasedAssetReader>> for PakSource {
    fn from(value: Arc<dyn ErasedAssetReader>) -> Self {
        Self::Any(value)
    }
}

type MakeSource = dyn Fn() -> PakSource + Send + Sync + 'static;

/// The core plugin to enable reading from pakfiles. Note that if you do not explicitly set a source
/// ID using [`PakfilePlugin::with_source_id`], this _must_ be added before Bevy's asset plugin.
///
/// Note that when using [`PakfilePlugin::push_reader`], the pak will be loaded into memory, but
/// with [`PakfilePlugin::push_path`], the files will be mapped using [`memmap2`](https://crates.io/crates/memmap2).
/// On platforms that do not support memory mapping, all pakfiles will be loaded into memory before
/// they can be used.
///
/// ```no_run
/// # use bevy::prelude::*;
/// # use bevy_mod_pakfile::PakfilePlugin;
///
/// let id1_path = std::env::current_dir().unwrap().join("id1");
/// let mut app = App::new();
/// app.add_plugins(PakfilePlugin::from_paths([id1_path.display()]))
///     .add_plugins(DefaultPlugins);
/// ```
///
/// If the uppermost source in the stack (the last one pushed) was added with
/// [`PakfilePlugin::push_path`], the asset source also gets an
/// [`AssetWriter`](bevy_asset::io::AssetWriter) that writes into that directory. Written files are
/// visible to subsequent reads, since loose files in a directory take precedence over its paks.
pub struct PakfilePlugin {
    sources: Vec<Arc<MakeSource>>,
    source_id: AssetSourceId<'static>,
    writer_root: Option<PathBuf>,
}

impl Default for PakfilePlugin {
    fn default() -> Self {
        Self::from_paths::<[&str; 0]>([])
    }
}

impl PakfilePlugin {
    /// Create a new empty [`PakfilePlugin`]. Note that if you add this to an app without adding any
    /// directories with [`PakfilePlugin::push_path`] or [`PakfilePlugin::push_reader`] then trying
    /// to read any asset will fail.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a game directory to search for pakfiles. Note that paths are evaluated in reverse order,
    /// so if you want to have a mod `foo` that depends on `id1`, you'd pass [`id1`, `foo`]. On
    /// platforms that support it, pakfiles in directories added using this method will be
    /// loaded using a memory map for maximum efficiency.
    pub fn push_path<P: Into<PathBuf>>(&mut self, path: P) -> &mut Self {
        let path = path.into();

        self.writer_root = Some(path.clone());
        self.sources.push(Arc::new(move || PakSource::from(path.clone())) as Arc<MakeSource>);

        self
    }

    /// Add an arbitrary source to search for pakfiles. The returned reader must be able to list
    /// directories. If you want to use an [`AssetReader`] that is not able to do this, such as
    /// web sources, you should implement a wrapper that shims in this ability - e.g. by
    /// searching for `pak0.pak`, `pak1.pak`, etc and returning the paths that resolve.
    pub fn push_reader<MkReader>(&mut self, make_reader: MkReader) -> &mut Self
    where
        MkReader: Fn() -> Box<dyn ErasedAssetReader> + Send + Sync + 'static,
    {
        // Arbitrary readers can't be written to, so the stack is no longer writable.
        self.writer_root = None;
        self.sources.push(Arc::new(move || {
            PakSource::from(Arc::<dyn ErasedAssetReader>::from(make_reader()))
        }) as Arc<MakeSource>);

        self
    }

    /// Create a `PakfilePlugin` from a list of game paths. Paths are evaluated in reverse order, so
    /// if you want to have a mod `foo` that depends on `id1`, you'd pass [`id1`, `foo`].
    pub fn from_paths<I>(paths: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<PathBuf>,
    {
        let mut this =
            Self { sources: Vec::new(), source_id: AssetSourceId::Default, writer_root: None };

        for path in paths {
            this.push_path(path);
        }

        this
    }

    /// Set the source ID that assets in the underlying pakfiles will be accessed using. By default,
    /// this will register to the default asset source.
    pub fn with_source_id(&mut self, source_id: AssetSourceId<'_>) -> &mut Self {
        self.source_id = source_id.into_owned();

        self
    }
}

struct PakCollection {
    readers: SetOnce<Box<[Box<dyn ErasedAssetReader>]>>,
    dir_reader: PakSource,
}

struct VfsCollection {
    inner: Box<[Box<dyn ErasedAssetReader>]>,
    /// The uppermost directory, if it is writable. Directory listings are only of this directory.
    writer_root: Option<PathBuf>,
}

impl PakCollection {
    async fn readers<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a dyn ErasedAssetReader> {
        // We need this for the types of the returned iterators to be the same.
        #[expect(clippy::borrowed_box)]
        let deref_box = |r: &'a Box<dyn ErasedAssetReader>| -> &'a dyn ErasedAssetReader { &**r };
        if let Some(readers) = self.readers.get() {
            readers.iter().map(deref_box)
        } else {
            let mut dir = match AssetReader::read_directory(&self.dir_reader, Path::new("")).await {
                Ok(dir) => dir,
                Err(e) => {
                    log::error!("Could not read pakfile directory: {e}");
                    let _ = self.readers.set(Box::new([]));
                    return self.readers.wait().await.iter().map(deref_box);
                }
            };

            let mut pakfiles = Vec::new();

            while let Some(file) = dir.next().await {
                let file_extension_is_pak =
                    file.extension().map(|ext| ext.eq_ignore_ascii_case("pak")).unwrap_or(false);

                if !file_extension_is_pak {
                    continue;
                }

                let pakfile = match self.dir_reader.load_pak(&file).await {
                    Ok(pakfile) => pakfile,
                    Err(e) => {
                        let file = file.display();
                        log::warn!("Could not load pakfile {file}: {e}");
                        continue;
                    }
                };

                pakfiles.push(pakfile);
            }

            pakfiles.sort_unstable_by(|a, b| a.name().cmp(b.name()));

            let mut pakfiles = pakfiles
                .into_iter()
                .map(|pakfile| Box::new(pakfile) as Box<dyn ErasedAssetReader>)
                .collect::<Vec<_>>();

            // Allow files directly in the root to override others.
            // Pakfiles are checked in last->first order.
            pakfiles.push(Box::new(self.dir_reader.clone()));

            let _ = self.readers.set(pakfiles.into_boxed_slice());

            self.readers.wait().await.iter().map(deref_box)
        }
    }
}

// TODO: We should have a `bevy_mod_glob_reader` package that adds glob support to readers.
// TODO: This isn't specific to pakfiles, `VfsCollection` is more generic. Maybe glob and overlay
// should be part of the same package?
impl AssetReader for VfsCollection {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        if let Some(listing) =
            self.writer_root.as_deref().and_then(|root| read_writable_listing(root, path))
        {
            return Ok(Box::new(VecReader::new(listing?)) as Box<dyn Reader + 'a>);
        }

        let mut err = AssetReaderError::NotFound(path.to_owned());

        for reader in self.inner.iter().rev() {
            match reader.read(path).await {
                Ok(reader) => return Ok(reader),
                Err(e) => err = e,
            }
        }

        Err(err)
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let mut err = AssetReaderError::NotFound(path.to_owned());

        for reader in self.inner.iter().rev() {
            match reader.read_meta(path).await {
                Ok(reader) => return Ok(reader),
                Err(e) => err = e,
            }
        }

        Err(err)
    }

    async fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<PathStream>, AssetReaderError> {
        let path = path.to_owned();

        let out = futures::future::join_all(self.inner.iter().map(|reader| async {
            match reader.read_directory(&path).await {
                Ok(paths) => paths.collect::<Vec<_>>().await,
                Err(_) => Vec::new(),
            }
        }))
        .await;

        let out = out.into_iter().flatten().collect::<HashSet<_>>();

        Ok(Box::new(futures::stream::iter(out)))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        let mut err = AssetReaderError::NotFound(path.to_owned());

        for reader in self.inner.iter().rev() {
            match reader.is_directory(path).await {
                Ok(is_directory) => return Ok(is_directory),
                Err(e) => err = e,
            }
        }

        Err(err)
    }
}

impl AssetReader for PakCollection {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        for reader in self.readers().await.rev() {
            if let Ok(reader) = reader.read(path).await {
                return Ok(reader);
            }
        }

        ErasedAssetReader::read(&self.dir_reader, path).await
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        for reader in self.readers().await.rev() {
            if let Ok(reader) = reader.read_meta(path).await {
                return Ok(reader);
            }
        }

        ErasedAssetReader::read_meta(&self.dir_reader, path).await
    }

    async fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<PathStream>, AssetReaderError> {
        let path = path.to_owned();

        let out = futures::future::join_all(
            self.readers()
                .await
                .rev()
                .chain(std::iter::once(&self.dir_reader as &dyn ErasedAssetReader))
                .map(|reader| async {
                    match reader.read_directory(&path).await {
                        Ok(paths) => paths.collect::<Vec<_>>().await,
                        Err(_) => Vec::new(),
                    }
                }),
        )
        .await;

        let out = out.into_iter().flatten().collect::<HashSet<_>>();

        Ok(Box::new(futures::stream::iter(out)))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        for reader in self.readers().await.rev() {
            if let Ok(is_dir) = reader.is_directory(path).await {
                return Ok(is_dir);
            }
        }

        ErasedAssetReader::is_directory(&self.dir_reader, path).await
    }
}

impl Plugin for PakfilePlugin {
    fn build(&self, app: &mut bevy_app::App) {
        let sources = self.sources.clone();
        let listing_root = self.writer_root.clone();
        let mut builder = AssetSourceBuilder::new(move || {
            let asset_readers = sources
                .iter()
                .map(|reader| {
                    Box::new(PakCollection { readers: SetOnce::new(), dir_reader: reader() })
                        as Box<dyn ErasedAssetReader + 'static>
                })
                .collect::<Vec<_>>()
                .into_boxed_slice();

            Box::new(VfsCollection { inner: asset_readers, writer_root: listing_root.clone() })
        });

        if let Some(root) = self.writer_root.clone() {
            builder = builder.with_writer(move |create_root| {
                Some(Box::new(FileAssetWriter::new(&root, create_root))
                    as Box<dyn ErasedAssetWriter>)
            });
        }

        app.register_asset_source(self.source_id.clone(), builder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_are_synthesized() {
        let root =
            std::env::temp_dir().join(format!("pakfile-listing-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("saves/sub")).unwrap();
        std::fs::write(root.join("saves/a.sav"), b"a").unwrap();
        std::fs::write(root.join("saves/a.png"), b"png").unwrap();

        let listing = read_listing(&root, Path::new("saves/meta.json")).unwrap().unwrap();
        let mut listing: DirectoryListing = serde_json::from_slice(&listing).unwrap();
        listing.files.sort_by(|a, b| a.name.cmp(&b.name));
        let names = listing.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["a.png", "a.sav"]);
        assert!(listing.files.iter().all(|f| f.modified > 0));

        // Other files, missing directories and real files called `meta.json` aren't listings.
        assert!(read_listing(&root, Path::new("saves/a.sav")).is_none());
        assert!(read_listing(&root, Path::new("missing/meta.json")).is_none());
        std::fs::write(root.join("saves/meta.json"), b"{}").unwrap();
        assert!(read_listing(&root, Path::new("saves/meta.json")).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn listings_only_come_from_the_writable_directory() {
        let root =
            std::env::temp_dir().join(format!("pakfile-writable-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (lower, upper) = (root.join("lower"), root.join("upper"));
        std::fs::create_dir_all(lower.join("saves")).unwrap();
        std::fs::create_dir_all(&upper).unwrap();
        std::fs::write(lower.join("saves/a.sav"), b"a").unwrap();

        let vfs = VfsCollection {
            inner: [&lower, &upper]
                .into_iter()
                .map(|dir| Box::new(PakSource::from(dir.clone())) as Box<dyn ErasedAssetReader>)
                .collect(),
            writer_root: Some(upper.clone()),
        };
        let names = || {
            let mut bytes = Vec::new();
            futures::executor::block_on(async {
                let mut reader = AssetReader::read(&vfs, Path::new("saves/meta.json")).await?;
                reader.read_to_end(&mut bytes).await?;
                Ok::<_, AssetReaderError>(())
            })
            .unwrap();
            let listing: DirectoryListing = serde_json::from_slice(&bytes).unwrap();
            listing.files.into_iter().map(|file| file.name).collect::<Vec<_>>()
        };

        // The lower directory's saves aren't listed, even before the upper one has any.
        assert!(names().is_empty());
        std::fs::create_dir_all(upper.join("saves")).unwrap();
        std::fs::write(upper.join("saves/b.sav"), b"b").unwrap();
        assert_eq!(names(), ["b.sav"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}

//! Downloading the latest release and extracting its game directory. This runs on a thread of
//! its own, and reports its progress through [`Progress`].

use std::{
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use bevy::log::warn;
use serde::Deserialize;
use snafu::{ResultExt as _, Snafu};

/// The name of the release asset to download.
pub const RELEASE_ASSET: &str = "full.zip";
/// The game directory that the release contains, and which is extracted.
pub const GAME_DIR: &str = "id1";

const USER_AGENT: &str = concat!("seismon-lq-downloader/", env!("CARGO_PKG_VERSION"));
/// Created inside the target directory while downloading and extracting, then removed.
const TEMP_DIR: &str = ".librequake-download";
/// How many of the most recent releases to look through for one with a [`RELEASE_ASSET`].
const RELEASES_PER_PAGE: u32 = 20;

/// Where a build of LibreQuake comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Official releases from `lavenderdotpet/LibreQuake`.
    Official,
    /// Unofficial nightly builds from `eira-fransham/LibreQuake`, which are prereleases.
    Nightly,
}

impl Channel {
    /// The GitHub repository that releases are downloaded from.
    pub const fn repo(self) -> &'static str {
        match self {
            Self::Official => "lavenderdotpet/LibreQuake",
            Self::Nightly => "eira-fransham/LibreQuake",
        }
    }

    /// The GitHub API endpoint listing the repository's most recent releases.
    pub fn releases_url(self) -> String {
        format!(
            "https://api.github.com/repos/{}/releases?per_page={RELEASES_PER_PAGE}",
            self.repo()
        )
    }

    fn allows_prereleases(self) -> bool {
        match self {
            Self::Official => false,
            Self::Nightly => true,
        }
    }
}

/// The most recent release of a [`Channel`] that can be installed.
#[derive(Debug, Clone)]
pub(crate) struct LatestRelease {
    pub(crate) tag: String,
    /// The date that the [`RELEASE_ASSET`] was built (uploaded), as `YYYY-MM-DD`.
    pub(crate) built: String,
    pub(crate) url: String,
    pub(crate) size: u64,
}

#[derive(Default)]
pub(crate) struct Progress {
    release: OnceLock<String>,
    /// The URL of the archive being downloaded, once known.
    pub(crate) url: OnceLock<String>,
    /// Bytes downloaded so far.
    downloaded: AtomicU64,
    /// The size of the download, or 0 if unknown.
    total: AtomicU64,
    extracting: AtomicBool,
    /// Files extracted so far.
    extracted: AtomicU64,
    /// The number of files in the archive.
    files: AtomicU64,
    pub(crate) cancelled: AtomicBool,
}

impl Progress {
    pub(crate) fn describe(&self) -> String {
        const MB: u64 = 1024 * 1024;

        let name = match self.release.get() {
            Some(tag) => format!("LibreQuake {tag}"),
            None => "LibreQuake".into(),
        };

        if self.extracting.load(Ordering::Relaxed) {
            let done = self.extracted.load(Ordering::Relaxed);
            let files = self.files.load(Ordering::Relaxed);
            return format!("Extracting {name}...\n\n{done}/{files} files");
        }

        let done = self.downloaded.load(Ordering::Relaxed);
        match self.total.load(Ordering::Relaxed) {
            0 if done == 0 => "Finding the latest release...".into(),
            0 => format!("Downloading {name}...\n\n{} MB", done / MB),
            total => format!(
                "Downloading {name}...\n\n{}% ({}/{} MB)",
                done * 100 / total,
                done / MB,
                total.div_ceil(MB),
            ),
        }
    }
}

#[derive(Debug, Snafu)]
pub(crate) enum DownloadError {
    #[snafu(display("Couldn't fetch {url}: {source}"))]
    Http { url: String, source: Box<ureq::Error> },
    #[snafu(display("Couldn't read the release list: {source}"))]
    ReleaseJson { source: serde_json::Error },
    #[snafu(display("No release of {repo} has a {RELEASE_ASSET} yet"))]
    NoRelease { repo: &'static str },
    #[snafu(display("{}: {source}", path.display()))]
    Io { path: PathBuf, source: io::Error },
    #[snafu(display("Download interrupted: {source}"))]
    Read { source: io::Error },
    #[snafu(display("Invalid archive: {source}"))]
    Zip { source: zip::result::ZipError },
    #[snafu(display("The archive doesn't contain {GAME_DIR}/pak0.pak"))]
    MissingPak,
    #[snafu(display("Cancelled"))]
    Cancelled,
    #[snafu(display("The download thread crashed"))]
    ThreadPanicked,
}

/// The parts of a release from GitHub's releases API that we use.
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    /// `uploaded` once the asset can be downloaded.
    state: String,
    browser_download_url: String,
    size: u64,
    /// An ISO 8601 timestamp.
    updated_at: String,
}

/// Makes an HTTP agent, with `timeout` for each request (including reading the response) if given.
fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_global(timeout)
        .timeout_connect(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::http::Response<ureq::Body>, DownloadError> {
    agent.get(url).call().map_err(Box::new).context(HttpSnafu { url })
}

/// Finds the most recent release of `channel` with an uploaded [`RELEASE_ASSET`], giving up after
/// `timeout` if given.
pub(crate) fn find_latest(
    channel: Channel,
    timeout: Option<Duration>,
) -> Result<LatestRelease, DownloadError> {
    let url = channel.releases_url();
    let mut response = get(&agent(timeout), &url)?;
    let releases: Vec<Release> =
        serde_json::from_reader(response.body_mut().as_reader()).context(ReleaseJsonSnafu)?;

    latest_release(channel, releases).ok_or(DownloadError::NoRelease { repo: channel.repo() })
}

fn latest_release(channel: Channel, releases: Vec<Release>) -> Option<LatestRelease> {
    releases
        .into_iter()
        .filter(|release| !release.draft && (channel.allows_prereleases() || !release.prerelease))
        .filter_map(|release| {
            // A release's assets are uploaded after it's created, so the newest release might not
            // have one yet.
            let asset = release
                .assets
                .into_iter()
                .find(|asset| asset.name == RELEASE_ASSET && asset.state == "uploaded")?;
            Some(LatestRelease {
                tag: release.tag_name,
                built: asset.updated_at.get(..10).unwrap_or(&asset.updated_at).to_owned(),
                url: asset.browser_download_url,
                size: asset.size,
            })
        })
        // ISO 8601 timestamps sort chronologically. `updated_at` was cut down to a date above, so
        // ties are broken by the API's order, which is newest first.
        .reduce(|newest, release| if release.built > newest.built { release } else { newest })
}

/// Downloads the latest release of `channel` and extracts its `id1` into `target_dir`. If the
/// latest release was already found, it can be passed as `release`.
pub(crate) fn install(
    target_dir: &Path,
    channel: Channel,
    release: Option<LatestRelease>,
    progress: &Progress,
) -> Result<(), DownloadError> {
    let temp = target_dir.join(TEMP_DIR);
    // Clear out anything left behind by an earlier attempt.
    if temp.exists() {
        fs::remove_dir_all(&temp).context(IoSnafu { path: &temp })?;
    }
    fs::create_dir_all(&temp).context(IoSnafu { path: &temp })?;

    let result = download_and_extract(target_dir, &temp, channel, release, progress);
    // The temporary directory is only useful for debugging a failure, and a retry clears it.
    if result.is_ok() {
        let _ = fs::remove_dir_all(&temp);
    }
    result
}

fn download_and_extract(
    target_dir: &Path,
    temp: &Path,
    channel: Channel,
    release: Option<LatestRelease>,
    progress: &Progress,
) -> Result<(), DownloadError> {
    let release = match release {
        Some(release) => release,
        None => find_latest(channel, Some(Duration::from_secs(60)))?,
    };
    let _ = progress.release.set(release.tag.clone());
    let _ = progress.url.set(release.url.clone());
    progress.total.store(release.size, Ordering::Relaxed);

    let archive_path = temp.join(RELEASE_ASSET);
    download(&release.url, &archive_path, progress)?;

    progress.extracting.store(true, Ordering::Relaxed);
    let extracted = temp.join(GAME_DIR);
    extract(&archive_path, &extracted, progress)?;

    if !extracted.join("pak0.pak").is_file() {
        return MissingPakSnafu.fail();
    }

    let dest = target_dir.join(GAME_DIR);
    fs::rename(&extracted, &dest).context(IoSnafu { path: dest })
}

fn download(url: &str, dest: &Path, progress: &Progress) -> Result<(), DownloadError> {
    // No overall timeout, as the archive is large and connections can be slow.
    let mut response = get(&agent(None), url)?;
    if let Some(len) = response.body().content_length() {
        progress.total.store(len, Ordering::Relaxed);
    }

    let mut reader = response.body_mut().as_reader();
    let mut file = io::BufWriter::new(fs::File::create(dest).context(IoSnafu { path: dest })?);
    let mut buf = vec![0; 64 * 1024];
    loop {
        if progress.cancelled.load(Ordering::Relaxed) {
            return CancelledSnafu.fail();
        }

        let read = reader.read(&mut buf).context(ReadSnafu)?;
        if read == 0 {
            break;
        }

        file.write_all(&buf[..read]).context(IoSnafu { path: dest })?;
        progress.downloaded.fetch_add(read as u64, Ordering::Relaxed);
    }

    file.flush().context(IoSnafu { path: dest })
}

/// Extracts the files under `<release>/id1/` in the archive into `dest`.
fn extract(archive: &Path, dest: &Path, progress: &Progress) -> Result<(), DownloadError> {
    let file = fs::File::open(archive).context(IoSnafu { path: archive })?;
    let mut zip = zip::ZipArchive::new(io::BufReader::new(file)).context(ZipSnafu)?;
    progress.files.store(zip.len() as u64, Ordering::Relaxed);

    for i in 0..zip.len() {
        if progress.cancelled.load(Ordering::Relaxed) {
            return CancelledSnafu.fail();
        }

        let mut entry = zip.by_index(i).context(ZipSnafu)?;
        progress.extracted.fetch_add(1, Ordering::Relaxed);

        // `None` means that the path is absolute or escapes the archive.
        let Some(name) = entry.enclosed_name() else {
            warn!("Skipping archive entry with unsafe path {:?}", entry.name());
            continue;
        };
        let Some(relative) = game_relative_path(&name) else { continue };

        let out = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&out).context(IoSnafu { path: &out })?;
            continue;
        }

        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).context(IoSnafu { path: parent })?;
        }
        let mut file = fs::File::create(&out).context(IoSnafu { path: &out })?;
        io::copy(&mut entry, &mut file).context(IoSnafu { path: &out })?;
    }

    Ok(())
}

/// Given the path of an archive entry, returns its path relative to the game directory if it's
/// inside one. Releases are laid out as `<release>/id1/...`, but `id1/...` is accepted too.
fn game_relative_path(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    let mut skipped = 0;
    loop {
        let component = components.next()?;
        if component.as_os_str() == GAME_DIR {
            let rest = components.as_path();
            return (!rest.as_os_str().is_empty()).then(|| rest.to_owned());
        }

        skipped += 1;
        if skipped > 1 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_relative_paths() {
        let rel = |p: &str| game_relative_path(Path::new(p));
        assert_eq!(rel("full/id1/pak0.pak"), Some("pak0.pak".into()));
        assert_eq!(rel("full/id1/docs/guide.txt"), Some("docs/guide.txt".into()));
        assert_eq!(rel("id1/pak0.pak"), Some("pak0.pak".into()));
        assert_eq!(rel("full/id1"), None);
        assert_eq!(rel("full/readme.txt"), None);
        assert_eq!(rel("a/b/id1/pak0.pak"), None);
    }

    fn release(tag: &str, prerelease: bool, assets: &[(&str, &str, &str)]) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            assets: assets
                .iter()
                .map(|&(name, state, updated_at)| ReleaseAsset {
                    name: name.into(),
                    state: state.into(),
                    browser_download_url: format!("https://example.com/{tag}/{name}"),
                    size: 1,
                    updated_at: updated_at.into(),
                })
                .collect(),
        }
    }

    #[test]
    fn picks_latest_installable_release() {
        let releases = || {
            vec![
                // Still building.
                release("nightly-3", true, &[("full.zip", "starter", "2026-12-03T00:00:00Z")]),
                release("nightly-2", true, &[("full.zip", "uploaded", "2026-12-02T00:00:00Z")]),
                release("v1", false, &[("full.zip", "uploaded", "2026-12-01T00:00:00Z")]),
                release("v0", false, &[("lite.zip", "uploaded", "2026-12-04T00:00:00Z")]),
            ]
        };

        let nightly = latest_release(Channel::Nightly, releases()).unwrap();
        assert_eq!((&*nightly.tag, &*nightly.built), ("nightly-2", "2026-12-02"));

        let official = latest_release(Channel::Official, releases()).unwrap();
        assert_eq!((&*official.tag, &*official.built), ("v1", "2026-12-01"));
        assert_eq!(official.url, "https://example.com/v1/full.zip");

        assert!(latest_release(Channel::Official, releases().split_off(3)).is_none());
    }

    #[test]
    fn extracts_only_game_dir() {
        use zip::write::{SimpleFileOptions, ZipWriter};

        let root = std::env::temp_dir().join(format!("seismon-lq-extract-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();

        let archive = root.join("full.zip");
        let mut zip = ZipWriter::new(fs::File::create(&archive).unwrap());
        for (name, contents) in [
            ("full/readme.txt", "outside"),
            ("full/id1/pak0.pak", "pak"),
            ("full/id1/docs/guide.txt", "guide"),
            ("../escape.txt", "evil"),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(contents.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let dest = root.join("out");
        extract(&archive, &dest, &Progress::default()).unwrap();

        assert_eq!(fs::read_to_string(dest.join("pak0.pak")).unwrap(), "pak");
        assert_eq!(fs::read_to_string(dest.join("docs/guide.txt")).unwrap(), "guide");
        assert!(!dest.join("readme.txt").exists());
        assert!(!root.join("escape.txt").exists());

        fs::remove_dir_all(&root).unwrap();
    }

    /// Downloads the real release (over 100MB), so it's only run on request:
    /// `cargo test -p seismon-lq-downloader -- --ignored`.
    #[test]
    #[ignore = "downloads LibreQuake from GitHub"]
    fn installs_latest_release() {
        let target = std::env::temp_dir().join(format!("seismon-lq-test-{}", std::process::id()));
        fs::create_dir_all(&target).unwrap();

        let progress = Progress::default();
        install(&target, Channel::Official, None, &progress).unwrap();

        assert!(target.join(GAME_DIR).join("pak0.pak").is_file());
        assert!(!target.join(TEMP_DIR).exists());
        assert!(progress.release.get().is_some());
        assert_eq!(
            progress.downloaded.load(Ordering::Relaxed),
            progress.total.load(Ordering::Relaxed)
        );

        fs::remove_dir_all(&target).unwrap();
    }
}

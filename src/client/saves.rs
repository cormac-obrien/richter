//! The client's `save` and `load` commands.
//!
//! These wrap the server's `sv_save` and `sv_load` (see [`crate::server::save`]), adding:
//! - `save --quick` and `load --quick`, which save to a name made from the current time and load
//!   the last save made this session.
//! - A screenshot next to every save, with the same name and a `.png` extension (see
//!   [`crate::client::screenshot`]).
//! - The save and load screens (see [`crate::client::menu::saves`]), opened by `save` and `load`
//!   without a name.
//!
//! Saving from the save screen happens in two steps, so that the game doesn't change while the
//! save screen is open: `save` captures the game on the server (`sv_save` without a name) and takes
//! the screenshot, and choosing a name writes them (`sv_save --pending <name>`).

use std::path::{Path, PathBuf};

use bevy::{
    asset::{AssetLoader, LoadContext, io::Reader},
    prelude::*,
};
use bevy_mod_commands::{Cmd, ExecResult, RegisterCmdExt as _};
use bevy_mod_pakfile::{DIRECTORY_LISTING, DirectoryListing};
use chrono::{DateTime, TimeZone};
use clap::Parser;
use snafu::Snafu;

use crate::{
    client::{
        console::ForwardCmds,
        menu::saves::{SaveScreenMode, open_save_screen},
        screenshot::{
            ScreenshotLayers, ScreenshotPurpose, ScreenshotRequest, ScreenshotRequests,
            ScreenshotSize, write_png,
        },
    },
    server::save::{SAVE_DIR, SAVE_EXTENSION, save_path},
};

/// The size of save screenshots, whatever the size of the window.
pub(super) const SCREENSHOT_SIZE: UVec2 = UVec2::new(640, 360);

const SCREENSHOT_EXTENSION: &str = "png";

pub(super) fn build(app: &mut App) {
    app.init_asset::<SaveList>().init_asset_loader::<SaveListLoader>();
}

pub(super) fn register_commands(client: &mut EntityWorldMut) {
    client.command(cmd_save).command(cmd_load);
}

/// The last save that this client made, for `load --quick`.
///
/// This is only the path for now. It isn't remembered between sessions.
#[derive(Component, Debug, Default, Clone)]
pub struct LastSave(pub Option<PathBuf>);

/// The asset path of the listing of the saves directory (see [`bevy_mod_pakfile`]).
pub fn save_list_path() -> PathBuf {
    Path::new(SAVE_DIR).join(DIRECTORY_LISTING)
}

/// The path of the screenshot of the save at `path`.
pub fn screenshot_path(path: &Path) -> PathBuf {
    path.with_extension(SCREENSHOT_EXTENSION)
}

/// The name of a quick save made at `time`.
fn quicksave_name<Tz: TimeZone>(time: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    time.format("quicksave-%Y-%m-%d-%H-%M-%S").to_string()
}

/// The saves in the saves directory, newest first.
#[derive(Asset, TypePath, Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveList {
    pub saves: Vec<SaveEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveEntry {
    /// The file name of the save, e.g. `s1.sav`.
    pub file_name: String,
    /// When the save was written, in seconds since the Unix epoch.
    pub modified: u64,
}

impl SaveEntry {
    /// The name that the save is shown with, and loaded with: the file name, without the
    /// extension.
    pub fn name(&self) -> &str {
        Path::new(&self.file_name).file_stem().and_then(|s| s.to_str()).unwrap_or(&self.file_name)
    }

    /// The asset path of the save.
    pub fn path(&self) -> PathBuf {
        Path::new(SAVE_DIR).join(&self.file_name)
    }
}

impl SaveList {
    pub fn from_listing(listing: DirectoryListing) -> Self {
        let mut saves = listing
            .files
            .into_iter()
            .filter(|file| {
                Path::new(&file.name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(SAVE_EXTENSION))
            })
            .map(|file| SaveEntry { file_name: file.name, modified: file.modified })
            .collect::<Vec<_>>();
        saves.sort_by(|a, b| {
            b.modified.cmp(&a.modified).then_with(|| a.file_name.cmp(&b.file_name))
        });

        Self { saves }
    }
}

#[derive(Snafu, Debug)]
pub enum SaveListError {
    #[snafu(display("Failed to read the list of saves: {source}"))]
    Read { source: std::io::Error },
    #[snafu(display("Failed to parse the list of saves: {source}"))]
    Parse { source: serde_json::Error },
}

/// Loads the listing of the saves directory as a [`SaveList`].
#[derive(Default, TypePath)]
pub struct SaveListLoader;

impl AssetLoader for SaveListLoader {
    type Asset = SaveList;
    type Settings = ();
    type Error = SaveListError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        _load_context: &mut LoadContext<'_>,
    ) -> Result<SaveList, SaveListError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.map_err(|source| SaveListError::Read { source })?;
        let listing = serde_json::from_slice::<DirectoryListing>(&bytes)
            .map_err(|source| SaveListError::Parse { source })?;

        Ok(SaveList::from_listing(listing))
    }

    fn extensions(&self) -> &[&str] {
        &["json"]
    }
}

/// The screenshot for the save that the save screen will write.
#[derive(Resource, Debug)]
pub struct PendingSaveScreenshot(pub Image);

/// Requests a world-only screenshot for a save.
fn request_screenshot(requests: &mut ScreenshotRequests, purpose: ScreenshotPurpose) {
    requests.request(ScreenshotRequest {
        size: ScreenshotSize::Fixed(SCREENSHOT_SIZE),
        layers: ScreenshotLayers::default(),
        purpose,
    });
}

/// Writes the screenshot of the save at `save_path` in the background.
pub fn write_screenshot(assets: AssetServer, image: Image, save_path: PathBuf) {
    write_png(assets, image, screenshot_path(&save_path));
}

/// Saves the game as `name`: either the current game, or with `pending` the game captured when
/// the save screen was opened. Returns the path of the save.
pub fn commit_save(
    forward: &mut ForwardCmds,
    client: Entity,
    last_save: &mut LastSave,
    name: &str,
    pending: bool,
) -> Result<PathBuf, String> {
    let path = save_path(name).map_err(|e| e.to_string())?;

    let args =
        if pending { vec!["--pending".to_owned(), name.to_owned()] } else { vec![name.to_owned()] };
    forward.forward(client, Cmd("sv_save".into(), args.into_boxed_slice()));
    last_save.0 = Some(path.clone());

    Ok(path)
}

/// Loads the save called `name`.
pub fn commit_load(forward: &mut ForwardCmds, client: Entity, name: &str) {
    forward.forward(client, Cmd("sv_load".into(), vec![name.to_owned()].into_boxed_slice()));
}

#[derive(Parser, Debug)]
#[command(name = "save", about = "Save the game. Without a name, opens the save screen")]
struct SaveCmd {
    /// The name of the save.
    name: Option<String>,
    /// Save to a new file named after the current time.
    #[arg(long, conflicts_with = "name")]
    quick: bool,
}

fn cmd_save(
    In((caller, SaveCmd { name, quick })): In<(Entity, SaveCmd)>,
    mut forward: ForwardCmds,
    mut last_saves: Query<&mut LastSave>,
    mut screenshots: ResMut<ScreenshotRequests>,
) -> ExecResult {
    let Ok(mut last_save) = last_saves.get_mut(caller) else {
        return "`save` must be run on a client".into();
    };
    // The server would refuse, but the save screen would already be open by the time it did.
    if !forward.playing_local_game(caller) {
        return "Not playing a local game".into();
    }

    let name = if quick { Some(quicksave_name(chrono::Local::now())) } else { name };
    let Some(name) = name else {
        forward.forward(caller, Cmd::from("sv_save"));
        request_screenshot(&mut screenshots, ScreenshotPurpose::SaveScreen);
        return ExecResult::default();
    };

    match commit_save(&mut forward, caller, &mut last_save, &name, false) {
        Ok(path) => {
            request_screenshot(&mut screenshots, ScreenshotPurpose::Save(path));
            ExecResult::default()
        }
        Err(e) => e.into(),
    }
}

#[derive(Parser, Debug)]
#[command(name = "load", about = "Load a saved game. Without a name, opens the load screen")]
struct LoadCmd {
    /// The name of the save.
    name: Option<String>,
    /// Load the last save made this session.
    #[arg(long, conflicts_with = "name")]
    quick: bool,
}

fn cmd_load(
    In((caller, LoadCmd { name, quick })): In<(Entity, LoadCmd)>,
    mut forward: ForwardCmds,
    last_saves: Query<&LastSave>,
    mut commands: Commands,
) -> ExecResult {
    let name = if quick {
        let last = last_saves.get(caller).ok().and_then(|last| last.0.as_deref());
        let Some(file_name) = last.and_then(Path::file_name).and_then(|name| name.to_str()) else {
            return "No game has been saved yet".into();
        };
        file_name.to_owned()
    } else if let Some(name) = name {
        name
    } else {
        commands.queue(|world: &mut World| open_save_screen(world, SaveScreenMode::Load));
        return ExecResult::default();
    };

    commit_load(&mut forward, caller, &name);
    ExecResult::default()
}

#[cfg(test)]
mod tests {
    use bevy_mod_pakfile::ListedFile;
    use chrono::Utc;

    use super::*;

    #[test]
    fn quicksave_names() {
        let time = Utc.with_ymd_and_hms(2026, 11, 30, 9, 5, 7).unwrap();
        assert_eq!(quicksave_name(time), "quicksave-2026-11-30-09-05-07");
        assert!(save_path(&quicksave_name(time)).is_ok());
    }

    #[test]
    fn save_lists_are_filtered_and_sorted() {
        let file = |name: &str, modified| ListedFile { name: name.into(), modified };
        let list = SaveList::from_listing(DirectoryListing {
            files: vec![
                file("old.sav", 1),
                file("old.png", 1),
                file("new.SAV", 3),
                file("b.sav", 2),
                file("a.sav", 2),
            ],
        });
        let names = list.saves.iter().map(SaveEntry::name).collect::<Vec<_>>();
        assert_eq!(names, ["new", "a", "b", "old"]);
        assert_eq!(list.saves[0].path(), Path::new("saves/new.SAV"));
        assert_eq!(screenshot_path(&list.saves[0].path()), Path::new("saves/new.png"));
    }

    #[test]
    fn command_arguments() {
        let save = |args: &[&str]| {
            SaveCmd::try_parse_from(std::iter::once("save").chain(args.iter().copied()))
        };
        assert!(matches!(save(&[]), Ok(SaveCmd { name: None, quick: false })));
        assert!(matches!(save(&["--quick"]), Ok(SaveCmd { name: None, quick: true })));
        assert!(matches!(save(&["a"]), Ok(SaveCmd { name: Some(_), quick: false })));
        assert!(save(&["--quick", "a"]).is_err());

        let load = |args: &[&str]| {
            LoadCmd::try_parse_from(std::iter::once("load").chain(args.iter().copied()))
        };
        assert!(matches!(load(&["--quick"]), Ok(LoadCmd { name: None, quick: true })));
        assert!(load(&["--quick", "a"]).is_err());
    }
}

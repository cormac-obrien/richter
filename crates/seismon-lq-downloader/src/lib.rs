//! # `seismon-lq-downloader`
//!
//! A self-contained Bevy plugin that offers to download [LibreQuake](https://github.com/lavenderdotpet/LibreQuake)
//! when no Quake data directory (`id1`) can be found. Either the latest official release or the
//! latest unofficial nightly build is found using GitHub's releases API, and the `id1` directory
//! of its "full" archive is extracted into a target directory.
//!
//! Use [`run`] to run the downloader in an app of its own, or add [`LibreQuakeDownloaderPlugin`]
//! to an app with [`DefaultPlugins`] yourself.
//!
//! Downloading to the local filesystem isn't possible on the web, so this crate is empty there.

#![cfg(not(target_family = "wasm"))]

mod install;

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, atomic::Ordering},
    thread::{self, JoinHandle},
    time::Duration,
};

use bevy::{
    asset::embedded_asset,
    audio::AudioPlugin,
    image::TextureAtlasLayout,
    picking::{
        events::{PointerClick, PointerOver},
        pointer::PointerButton,
    },
    prelude::*,
    ui::widget::NodeImageMode,
    window::PresentMode,
};
use bevy_mod_atlas_text::{AtlasText, AtlasTextPlugin, gold_text, grid_layout};
use seismon_utils::QString;

use self::install::{DownloadError, LatestRelease, Progress, find_latest, install};

pub use self::install::{Channel, GAME_DIR, RELEASE_ASSET};

const CONBACK: &str = "embedded://seismon_lq_downloader/assets/conback.png";
const CONCHARS: &str = "embedded://seismon_lq_downloader/assets/conchars.png";
const GLYPH_SIZE: u32 = 8;
/// The width of a line of text, in glyphs. Text is wrapped by hand, as [`AtlasText`] wraps
/// between glyphs rather than words.
const LINE_WIDTH: usize = 40;
/// How long to wait to find out the dates of the latest releases before showing them as unknown.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// How the downloader finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    /// LibreQuake was installed into the target directory.
    Installed,
    /// The user quit without installing LibreQuake.
    Quit,
}

/// Shows a prompt offering to download LibreQuake into `target_dir`, and does so if the user
/// accepts. Once finished, `outcome` is set and [`AppExit::Success`] is written.
pub struct LibreQuakeDownloaderPlugin {
    /// The directory to put `id1` into.
    pub target_dir: PathBuf,
    /// Set when the downloader finishes. If it's unset once the app exits (e.g. because the
    /// window was closed), the user quit.
    pub outcome: Arc<OnceLock<DownloadOutcome>>,
}

/// Runs the downloader in an app of its own, with its own window, returning once it finishes.
pub fn run(target_dir: PathBuf) -> DownloadOutcome {
    let outcome = Arc::new(OnceLock::new());

    App::new()
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Seismon".into(),
                        name: Some("seismon-engine".into()),
                        resolution: (1366, 768).into(),
                        present_mode: PresentMode::AutoVsync,
                        ..default()
                    }),
                    ..default()
                })
                .set(ImagePlugin::default_nearest())
                .disable::<AudioPlugin>(),
        )
        .add_plugins(LibreQuakeDownloaderPlugin { target_dir, outcome: outcome.clone() })
        .run();

    outcome.get().copied().unwrap_or(DownloadOutcome::Quit)
}

impl Plugin for LibreQuakeDownloaderPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "assets/conback.png");
        embedded_asset!(app, "assets/conchars.png");

        if !app.is_plugin_added::<AtlasTextPlugin>() {
            app.add_plugins(AtlasTextPlugin);
        }

        app.insert_resource(Settings {
            target_dir: self.target_dir.clone(),
            outcome: self.outcome.clone(),
        })
        .insert_resource(Releases {
            official: Lookup::start(Channel::Official),
            nightly: Lookup::start(Channel::Nightly),
        })
        .init_resource::<Phase>()
        .init_resource::<Selected>()
        .add_message::<Activate>()
        .add_systems(Startup, spawn_ui)
        .add_systems(
            Update,
            (
                (keyboard_input, poll_lookups),
                activate,
                poll_job,
                (spawn_options, update_message, update_source, update_options),
                (update_scale, size_options),
            )
                .chain(),
        );
    }
}

#[derive(Resource)]
struct Settings {
    target_dir: PathBuf,
    outcome: Arc<OnceLock<DownloadOutcome>>,
}

#[derive(Resource)]
struct Font {
    image: Handle<Image>,
    layout: Handle<TextureAtlasLayout>,
}

impl Font {
    fn text(&self, scale: u32) -> AtlasText {
        let size = Val::Px((GLYPH_SIZE * scale) as f32);
        AtlasText {
            text: QString::default(),
            image: self.image.clone().into(),
            layout: self.layout.clone(),
            glyph_size: (size, size),
            line_padding: UiRect::DEFAULT,
            justify: JustifyContent::Center,
        }
    }
}

/// Finding out the latest release of a [`Channel`], which runs on a thread of its own.
enum Lookup {
    Pending(JoinHandle<Result<LatestRelease, DownloadError>>),
    Found(LatestRelease),
    /// The lookup timed out or failed.
    Unknown,
}

impl Lookup {
    fn start(channel: Channel) -> Self {
        Self::Pending(thread::spawn(move || find_latest(channel, Some(LOOKUP_TIMEOUT))))
    }

    fn poll(&mut self, channel: Channel) {
        let Self::Pending(thread) = self else { return };
        if !thread.is_finished() {
            return;
        }

        let Self::Pending(thread) = std::mem::replace(self, Self::Unknown) else { unreachable!() };
        match thread.join() {
            Ok(Ok(release)) => *self = Self::Found(release),
            Ok(Err(e)) => warn!("Couldn't find the latest release of {}: {e}", channel.repo()),
            Err(_) => warn!("Finding the latest release of {} crashed", channel.repo()),
        }
    }

    /// The date that the latest release was built, for display.
    fn built(&self) -> &str {
        match self {
            Self::Pending(_) => "...",
            Self::Found(release) => &release.built,
            Self::Unknown => "unknown",
        }
    }

    fn release(&self) -> Option<LatestRelease> {
        match self {
            Self::Found(release) => Some(release.clone()),
            Self::Pending(_) | Self::Unknown => None,
        }
    }
}

/// The latest release of each [`Channel`], as found at startup.
#[derive(Resource)]
struct Releases {
    official: Lookup,
    nightly: Lookup,
}

impl Releases {
    fn get(&self, channel: Channel) -> &Lookup {
        match channel {
            Channel::Official => &self.official,
            Channel::Nightly => &self.nightly,
        }
    }
}

#[derive(Resource, Default)]
enum Phase {
    #[default]
    Prompt,
    Running(Job),
    Failed {
        channel: Channel,
        message: String,
    },
}

impl Phase {
    fn options(&self) -> &'static [Choice] {
        const CHOICES: &[Choice] = &[
            Choice::Download(Channel::Official),
            Choice::Download(Channel::Nightly),
            Choice::Quit,
        ];

        match self {
            Self::Prompt | Self::Failed { .. } => CHOICES,
            Self::Running(_) => &[Choice::Quit],
        }
    }
}

/// The index of the selected option.
#[derive(Resource, Default, PartialEq)]
struct Selected(usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Download(Channel),
    Quit,
}

impl Choice {
    fn label(self, releases: &Releases) -> String {
        match self {
            Self::Download(channel @ Channel::Official) => {
                format!("official release (built {})", releases.get(channel).built())
            }
            Self::Download(channel @ Channel::Nightly) => {
                format!("unofficial nightly (built {})", releases.get(channel).built())
            }
            Self::Quit => "quit".into(),
        }
    }
}

#[derive(Message)]
struct Activate(Choice);

#[derive(Component)]
struct MessageText;

/// The small text near the bottom of the screen saying where the download comes from.
#[derive(Component)]
struct SourceText;

#[derive(Component)]
struct OptionList;

#[derive(Component)]
struct OptionButton(usize);

/// The current glyph scale, chosen from the window size.
#[derive(Component, PartialEq, Clone, Copy)]
struct Scale(u32);

impl Scale {
    /// The scale of small text, such as [`SourceText`].
    fn small(self) -> u32 {
        (self.0 / 2).max(1)
    }
}

fn spawn_ui(mut commands: Commands, assets: Res<AssetServer>) {
    let font = Font {
        image: assets.load(CONCHARS),
        layout: assets.add(grid_layout(UVec2::splat(GLYPH_SIZE), 16, 16)),
    };
    let scale = Scale(2);

    commands.spawn(Camera2d);
    commands
        .spawn((
            Node {
                width: Val::Percent(100.),
                height: Val::Percent(100.),
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                row_gap: Val::Px(32.),
                ..default()
            },
            ImageNode {
                image: assets.load(CONBACK),
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            scale,
        ))
        .with_children(|root| {
            root.spawn((
                font.text(scale.0),
                MessageText,
                Node {
                    width: Val::Percent(100.),
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
            ));
            root.spawn((
                OptionList,
                Node {
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Center,
                    row_gap: Val::Px(8.),
                    ..default()
                },
            ));
            root.spawn((
                font.text(scale.small()),
                SourceText,
                Node {
                    position_type: PositionType::Absolute,
                    bottom: Val::Percent(6.),
                    width: Val::Percent(100.),
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
            ));
        });

    commands.insert_resource(font);
}

fn keyboard_input(
    keys: Res<ButtonInput<KeyCode>>,
    phase: Res<Phase>,
    mut selected: ResMut<Selected>,
    mut activate: MessageWriter<Activate>,
) {
    let options = phase.options();

    let prev = keys.any_just_pressed([KeyCode::ArrowUp, KeyCode::ArrowLeft]);
    let next = keys.any_just_pressed([KeyCode::ArrowDown, KeyCode::ArrowRight, KeyCode::Tab]);
    if prev {
        selected.0 = (selected.0 + options.len() - 1) % options.len();
    } else if next {
        selected.0 = (selected.0 + 1) % options.len();
    }

    if keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter, KeyCode::Space]) {
        if let Some(&choice) = options.get(selected.0) {
            activate.write(Activate(choice));
        }
    } else if keys.any_just_pressed([KeyCode::KeyQ, KeyCode::Escape]) {
        activate.write(Activate(Choice::Quit));
    }
}

fn poll_lookups(mut releases: ResMut<Releases>) {
    // Only mark `Releases` as changed when a lookup finishes.
    let releases = releases.bypass_change_detection();
    releases.official.poll(Channel::Official);
    releases.nightly.poll(Channel::Nightly);
}

fn activate(
    mut activations: MessageReader<Activate>,
    mut phase: ResMut<Phase>,
    mut selected: ResMut<Selected>,
    releases: Res<Releases>,
    settings: Res<Settings>,
    mut exit: MessageWriter<AppExit>,
) {
    // Only the first activation in a frame counts, as each can change the phase.
    let Some(&Activate(choice)) = activations.read().next() else { return };
    activations.clear();

    match choice {
        Choice::Download(channel) => {
            let release = releases.get(channel).release();
            *phase = Phase::Running(Job::start(settings.target_dir.clone(), channel, release));
            *selected = Selected(0);
        }
        Choice::Quit => {
            if let Phase::Running(job) = &*phase {
                // The thread is left to notice this, as the process is about to exit anyway.
                job.progress.cancelled.store(true, Ordering::Relaxed);
            }
            let _ = settings.outcome.set(DownloadOutcome::Quit);
            exit.write(AppExit::Success);
        }
    }
}

fn poll_job(
    mut phase: ResMut<Phase>,
    mut selected: ResMut<Selected>,
    settings: Res<Settings>,
    mut exit: MessageWriter<AppExit>,
) {
    // `Phase` is only marked as changed when the job finishes, as that respawns the options.
    let Phase::Running(job) = phase.bypass_change_detection() else { return };
    if !job.thread.as_ref().is_some_and(JoinHandle::is_finished) {
        return;
    }

    let channel = job.channel;
    let result = match job.thread.take().map(JoinHandle::join) {
        Some(Ok(result)) => result,
        Some(Err(_)) | None => Err(DownloadError::ThreadPanicked),
    };

    match result {
        Ok(()) => {
            info!("Installed LibreQuake into {}", settings.target_dir.display());
            let _ = settings.outcome.set(DownloadOutcome::Installed);
            exit.write(AppExit::Success);
        }
        Err(e) => {
            error!("Couldn't install LibreQuake from {}: {e}", channel.repo());
            *phase = Phase::Failed { channel, message: e.to_string() };
            // Select the option that failed, so that it can easily be retried.
            let index = phase.options().iter().position(|&c| c == Choice::Download(channel));
            *selected = Selected(index.unwrap_or(0));
        }
    }
}

/// Respawns the option buttons when the set of options changes.
fn spawn_options(
    mut commands: Commands,
    phase: Res<Phase>,
    font: Res<Font>,
    list: Single<Entity, With<OptionList>>,
    root: Single<&Scale>,
) {
    if !phase.is_changed() {
        return;
    }

    commands.entity(*list).despawn_related::<Children>().with_children(|list| {
        for (index, _) in phase.options().iter().enumerate() {
            list.spawn((
                font.text(root.0),
                OptionButton(index),
                Node { flex_direction: FlexDirection::Column, ..default() },
            ))
            .observe(move |_: On<PointerOver>, mut selected: ResMut<Selected>| {
                selected.set_if_neq(Selected(index));
            })
            .observe(
                move |click: On<PointerClick>,
                      phase: Res<Phase>,
                      mut activate: MessageWriter<Activate>| {
                    if click.button != PointerButton::Primary {
                        return;
                    }
                    if let Some(&choice) = phase.options().get(index) {
                        activate.write(Activate(choice));
                    }
                },
            );
        }
    });
}

fn update_message(phase: Res<Phase>, mut message: Single<&mut AtlasText, With<MessageText>>) {
    let text = match &*phase {
        Phase::Prompt => format!(
            "No Quake directory found.\n\n{}",
            wrap("Automatically download LibreQuake from GitHub?")
        ),
        Phase::Running(job) => job.progress.describe(),
        Phase::Failed { channel, message } => {
            let build = match channel {
                Channel::Official => "the official release",
                Channel::Nightly => "the unofficial nightly",
            };
            format!("Couldn't install {build}:\n\n{}", wrap(message))
        }
    };

    set_text(&mut message, text);
}

fn update_source(phase: Res<Phase>, mut source: Single<&mut AtlasText, With<SourceText>>) {
    let text = match &*phase {
        Phase::Running(job) => match job.progress.url.get() {
            Some(url) => format!("Downloading from {url}"),
            None => format!("Downloading from github.com/{}", job.channel.repo()),
        },
        Phase::Prompt | Phase::Failed { .. } => String::new(),
    };

    set_text(&mut source, text);
}

fn update_options(
    phase: Res<Phase>,
    selected: Res<Selected>,
    releases: Res<Releases>,
    mut buttons: Query<(&mut AtlasText, &OptionButton)>,
) {
    for (mut text, &OptionButton(index)) in &mut buttons {
        let Some(choice) = phase.options().get(index) else { continue };
        let label = choice.label(&releases);
        let label: QString = if index == selected.0 { gold_text(&label) } else { label.into() };

        if text.text.raw != label.raw {
            text.text = label;
        }
    }
}

/// Sets the text of an [`AtlasText`], only marking it as changed if it's different.
fn set_text(atlas_text: &mut AtlasText, text: String) {
    if *atlas_text.text.raw != *text.as_bytes() {
        atlas_text.text = text.into();
    }
}

/// Scales the text with the window, so that it covers roughly the same proportion of it as in
/// Quake's 320x200 console.
fn update_scale(
    window: Single<&Window>,
    mut root: Single<&mut Scale>,
    mut texts: Query<(&mut AtlasText, Has<SourceText>)>,
) {
    let width = window.resolution.width() / (GLYPH_SIZE * (LINE_WIDTH as u32 + 8)) as f32;
    let height = window.resolution.height() / (GLYPH_SIZE * 30) as f32;
    let scale = Scale(width.min(height).floor().max(1.) as u32);

    if **root == scale {
        return;
    }
    **root = scale;

    for (mut text, small) in &mut texts {
        let size = Val::Px((GLYPH_SIZE * if small { scale.small() } else { scale.0 }) as f32);
        text.glyph_size = (size, size);
    }
}

/// Sizes the option buttons to fit their labels. Without an explicit width, the lines of their
/// [`AtlasText`]s (which are as wide as their parent) collapse to nothing in the option list.
fn size_options(
    phase: Res<Phase>,
    releases: Res<Releases>,
    root: Single<&Scale>,
    mut buttons: Query<(&mut Node, &OptionButton)>,
) {
    for (mut node, &OptionButton(index)) in &mut buttons {
        let Some(choice) = phase.options().get(index) else { continue };
        let len = choice.label(&releases).len() as u32;
        let width = Val::Px((len * GLYPH_SIZE * root.0) as f32);
        if node.width != width {
            node.width = width;
        }
    }
}

/// Wraps `text` at word boundaries to fit in [`LINE_WIDTH`].
fn wrap(text: &str) -> String {
    let mut out = String::new();
    let mut line_len = 0;
    for word in text.split_whitespace() {
        if line_len > 0 && line_len + 1 + word.len() > LINE_WIDTH {
            out.push('\n');
            line_len = 0;
        } else if line_len > 0 {
            out.push(' ');
            line_len += 1;
        }
        out.push_str(word);
        line_len += word.len();
    }
    out
}

/// A download running on a thread of its own.
struct Job {
    channel: Channel,
    progress: Arc<Progress>,
    thread: Option<JoinHandle<Result<(), DownloadError>>>,
}

impl Job {
    fn start(target_dir: PathBuf, channel: Channel, release: Option<LatestRelease>) -> Self {
        let progress = Arc::new(Progress::default());
        let thread = {
            let progress = progress.clone();
            thread::spawn(move || install(&target_dir, channel, release, &progress))
        };

        Self { channel, progress, thread: Some(thread) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_at_words() {
        let wrapped =
            wrap("Automatically download LibreQuake from github.com/lavenderdotpet/LibreQuake?");
        assert_eq!(
            wrapped,
            "Automatically download LibreQuake from\ngithub.com/lavenderdotpet/LibreQuake?"
        );
        assert!(wrapped.lines().all(|line| line.len() <= LINE_WIDTH));
    }
}

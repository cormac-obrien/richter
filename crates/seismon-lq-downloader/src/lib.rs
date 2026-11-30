//! # `seismon-lq-downloader`
//!
//! A self-contained Bevy plugin that offers to download [LibreQuake](https://github.com/lavenderdotpet/LibreQuake)
//! when no Quake data directory (`id1`) can be found. The latest "full" release is fetched using
//! GitHub's releases API and its `id1` directory is extracted into a target directory.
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

use self::install::{DownloadError, Progress, install};

pub use self::install::{GAME_DIR, LATEST_RELEASE_URL, RELEASE_ASSET};

const CONBACK: &str = "embedded://seismon_lq_downloader/assets/conback.png";
const CONCHARS: &str = "embedded://seismon_lq_downloader/assets/conchars.png";
const GLYPH_SIZE: u32 = 8;
/// The width of a line of text, in glyphs. Text is wrapped by hand, as [`AtlasText`] wraps
/// between glyphs rather than words.
const LINE_WIDTH: usize = 40;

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
        .init_resource::<Phase>()
        .init_resource::<Selected>()
        .add_message::<Activate>()
        .add_systems(Startup, spawn_ui)
        .add_systems(
            Update,
            (
                keyboard_input,
                activate,
                poll_job,
                (spawn_options, update_message, update_options, update_scale, size_options),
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

#[derive(Resource, Default)]
enum Phase {
    #[default]
    Prompt,
    Running(Job),
    Failed(String),
}

impl Phase {
    fn options(&self) -> &'static [Choice] {
        match self {
            Self::Prompt => &[Choice::Yes, Choice::Quit],
            Self::Running(_) => &[Choice::Quit],
            Self::Failed(_) => &[Choice::Retry, Choice::Quit],
        }
    }
}

/// The index of the selected option.
#[derive(Resource, Default, PartialEq)]
struct Selected(usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Yes,
    Retry,
    Quit,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::Retry => "retry",
            Self::Quit => "quit",
        }
    }
}

#[derive(Message)]
struct Activate(Choice);

#[derive(Component)]
struct MessageText;

#[derive(Component)]
struct OptionRow;

#[derive(Component)]
struct OptionButton(usize);

/// The current glyph scale, chosen from the window size.
#[derive(Component, PartialEq, Clone, Copy)]
struct Scale(u32);

fn spawn_ui(mut commands: Commands, assets: Res<AssetServer>) {
    let font = Font {
        image: assets.load(CONCHARS),
        layout: assets.add(grid_layout(UVec2::splat(GLYPH_SIZE), 16, 16)),
    };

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
            Scale(2),
        ))
        .with_children(|root| {
            root.spawn((
                font.text(2),
                MessageText,
                Node {
                    width: Val::Percent(100.),
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
            ));
            root.spawn((
                OptionRow,
                Node {
                    flex_direction: FlexDirection::Row,
                    justify_content: JustifyContent::Center,
                    column_gap: Val::Px(48.),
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

    let prev = keys.any_just_pressed([KeyCode::ArrowLeft, KeyCode::ArrowUp]);
    let next = keys.any_just_pressed([KeyCode::ArrowRight, KeyCode::ArrowDown, KeyCode::Tab]);
    if prev {
        selected.0 = (selected.0 + options.len() - 1) % options.len();
    } else if next {
        selected.0 = (selected.0 + 1) % options.len();
    }

    if keys.any_just_pressed([KeyCode::Enter, KeyCode::NumpadEnter, KeyCode::Space]) {
        if let Some(&choice) = options.get(selected.0) {
            activate.write(Activate(choice));
        }
    } else if keys.just_pressed(KeyCode::KeyY) && options.contains(&Choice::Yes) {
        activate.write(Activate(Choice::Yes));
    } else if keys.just_pressed(KeyCode::KeyR) && options.contains(&Choice::Retry) {
        activate.write(Activate(Choice::Retry));
    } else if keys.any_just_pressed([KeyCode::KeyN, KeyCode::KeyQ, KeyCode::Escape]) {
        activate.write(Activate(Choice::Quit));
    }
}

fn activate(
    mut activations: MessageReader<Activate>,
    mut phase: ResMut<Phase>,
    mut selected: ResMut<Selected>,
    settings: Res<Settings>,
    mut exit: MessageWriter<AppExit>,
) {
    // Only the first activation in a frame counts, as each can change the phase.
    let Some(&Activate(choice)) = activations.read().next() else { return };
    activations.clear();

    match choice {
        Choice::Yes | Choice::Retry => {
            *phase = Phase::Running(Job::start(settings.target_dir.clone()));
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
            error!("Couldn't install LibreQuake: {e}");
            *phase = Phase::Failed(e.to_string());
            *selected = Selected(0);
        }
    }
}

/// Respawns the option buttons when the set of options changes.
fn spawn_options(
    mut commands: Commands,
    phase: Res<Phase>,
    font: Res<Font>,
    row: Single<Entity, With<OptionRow>>,
    root: Single<&Scale>,
) {
    if !phase.is_changed() {
        return;
    }

    commands.entity(*row).despawn_related::<Children>().with_children(|row| {
        for (index, _) in phase.options().iter().enumerate() {
            row.spawn((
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
            wrap("Automatically download LibreQuake from github.com/lavenderdotpet/LibreQuake?")
        ),
        Phase::Running(job) => job.progress.describe(),
        Phase::Failed(e) => format!("Couldn't install LibreQuake:\n\n{}", wrap(e)),
    };

    if *message.text.raw != *text.as_bytes() {
        message.text = text.into();
    }
}

fn update_options(
    phase: Res<Phase>,
    selected: Res<Selected>,
    mut buttons: Query<(&mut AtlasText, &OptionButton)>,
) {
    for (mut text, &OptionButton(index)) in &mut buttons {
        let Some(choice) = phase.options().get(index) else { continue };
        let label: QString =
            if index == selected.0 { gold_text(choice.label()) } else { choice.label().into() };

        if text.text.raw != label.raw {
            text.text = label;
        }
    }
}

/// Scales the text with the window, so that it covers roughly the same proportion of it as in
/// Quake's 320x200 console.
fn update_scale(
    window: Single<&Window>,
    mut root: Single<&mut Scale>,
    mut texts: Query<&mut AtlasText>,
) {
    let width = window.resolution.width() / (GLYPH_SIZE * (LINE_WIDTH as u32 + 8)) as f32;
    let height = window.resolution.height() / (GLYPH_SIZE * 30) as f32;
    let scale = Scale(width.min(height).floor().max(1.) as u32);

    if **root == scale {
        return;
    }
    **root = scale;

    let size = Val::Px((GLYPH_SIZE * scale.0) as f32);
    for mut text in &mut texts {
        text.glyph_size = (size, size);
    }
}

/// Sizes the option buttons to fit their labels. Without an explicit width, the lines of their
/// [`AtlasText`]s (which are as wide as their parent) collapse to nothing in the option row.
fn size_options(
    phase: Res<Phase>,
    root: Single<&Scale>,
    mut buttons: Query<(&mut Node, &OptionButton)>,
) {
    for (mut node, &OptionButton(index)) in &mut buttons {
        let Some(choice) = phase.options().get(index) else { continue };
        let width = Val::Px((choice.label().len() as u32 * GLYPH_SIZE * root.0) as f32);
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
    progress: Arc<Progress>,
    thread: Option<JoinHandle<Result<(), DownloadError>>>,
}

impl Job {
    fn start(target_dir: PathBuf) -> Self {
        let progress = Arc::new(Progress::default());
        let thread = {
            let progress = progress.clone();
            thread::spawn(move || install(&target_dir, &progress))
        };

        Self { progress, thread: Some(thread) }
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

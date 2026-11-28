//! Helpers shared by the integration tests that run the server headlessly.

use std::{path::PathBuf, time::Duration};

use bevy::{
    log::{self, LogPlugin},
    prelude::*,
    time::TimeUpdateStrategy,
};
use bevy_mod_pakfile::PakfilePlugin;
use bevy_trenchbroom::{
    TrenchBroomPlugins,
    config::{TrenchBroomConfig, WriteTrenchBroomConfigOnStartPlugin},
};
use seismon::{
    common::net::{ClientCmd, ClientMessage, MessageKind},
    server::SeismonServerPlugin,
};

/// The server's tick length (`TICK_RATE`).
pub const TICK: Duration = Duration::from_millis(50);
/// Give up if a level hasn't loaded after this many frames.
pub const MAX_LOAD_FRAMES: usize = 10_000;

pub fn build_app(quake_dir: PathBuf) -> App {
    build_app_with_dirs([quake_dir])
}

/// Builds the app with a stack of game directories, the last of which is checked first (and is
/// written to, e.g. by `save`).
pub fn build_app_with_dirs(game_dirs: impl IntoIterator<Item = PathBuf>) -> App {
    let mut app = App::new();

    app.add_plugins(PakfilePlugin::from_paths(game_dirs)).add_plugins(MinimalPlugins);

    if std::env::var("SEISMON_TEST_LOG").is_ok_and(|log_enabled| !log_enabled.is_empty()) {
        app.add_plugins(LogPlugin {
            level: log::Level::WARN,
            filter: std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()),
            ..default()
        });
    }

    app.add_plugins((
        AssetPlugin::default(),
        bevy::transform::TransformPlugin,
        bevy::image::ImagePlugin::default(),
        bevy::mesh::MeshPlugin,
        bevy::world_serialization::WorldSerializationPlugin,
    ))
    // The BSP loader creates materials, but nothing renders them.
    .init_asset::<StandardMaterial>()
    .init_asset::<bevy_trenchbroom::bsp::lighting::AnimatedLighting>()
    .add_plugins(
        TrenchBroomPlugins(TrenchBroomConfig { no_bsp_lighting: true, ..default() })
            .build()
            .disable::<WriteTrenchBroomConfigOnStartPlugin>(),
    )
    .add_plugins(SeismonServerPlugin)
    // Every `update` advances exactly one server tick.
    .insert_resource(TimeUpdateStrategy::ManualDuration(TICK));
    app.finish();
    app.cleanup();
    app
}

pub fn send(app: &mut App, cmd: ClientCmd) {
    let mut packet = Vec::new();
    cmd.serialize(&mut packet).unwrap();
    app.world_mut().write_message(ClientMessage {
        client_id: 0,
        packet: packet.into(),
        kind: MessageKind::Reliable,
    });
}

pub fn string_cmd(app: &mut App, cmd: &str) {
    send(app, ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
}

/// The `id1` directory given by `SEISMON_QUAKE_DIR`.
pub fn quake_dir() -> PathBuf {
    std::env::var_os("SEISMON_QUAKE_DIR").map(PathBuf::from).unwrap_or_else(|| {
        panic!("Set `SEISMON_QUAKE_DIR` to the path of the `id1` directory to run this test")
    })
}

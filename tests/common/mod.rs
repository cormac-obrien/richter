//! Helpers shared by the integration tests that run the server headlessly.

// Each test binary uses only some of these.
#![allow(dead_code)]

use std::{path::PathBuf, time::Duration};

use bevy::{
    log::{self, LogPlugin},
    prelude::*,
    time::TimeUpdateStrategy,
};
use bevy_mod_commands::{Cmd, RunCmd};
use bevy_mod_pakfile::PakfilePlugin;
use bevy_trenchbroom::{
    TrenchBroomPlugins,
    config::{TrenchBroomConfig, WriteTrenchBroomConfigOnStartPlugin},
};
use seismon::{
    common::net::{ClientCmd, ClientMessage, MessageKind},
    server::{
        SeismonServerPlugin,
        app::{ServerApp, build_server_app, insert_server_app, spawn_server_thread},
        spawn_server,
    },
};

/// The server's tick length (`TICK_RATE`).
pub const TICK: Duration = Duration::from_millis(50);
/// Give up if a level hasn't loaded after this many frames.
pub const MAX_LOAD_FRAMES: usize = 10_000;

pub fn build_app(quake_dir: PathBuf) -> TestApp {
    build_app_with_dirs([quake_dir])
}

/// Builds the app with a stack of game directories, the last of which is checked first (and is
/// written to, e.g. by `save`).
///
/// The server runs in the app's world, or in a sub-app of its own if `SEISMON_TEST_SERVER` is
/// `sub-app`.
pub fn build_app_with_dirs(game_dirs: impl IntoIterator<Item = PathBuf>) -> TestApp {
    let mode = match std::env::var("SEISMON_TEST_SERVER").as_deref() {
        Ok("sub-app") => ServerMode::SubApp,
        Ok("same-world") | Ok("") | Err(_) => ServerMode::SameWorld,
        Ok(other) => panic!("Unknown `SEISMON_TEST_SERVER` {other:?}"),
    };
    build_app_in(mode, game_dirs)
}

/// Where the test server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    /// In the app's world.
    SameWorld,
    /// In a sub-app of its own, as with `--listen-server sub-app`. The app's world owns the maps.
    SubApp,
    /// On a thread of its own, as with `--listen-server thread`. Its world can't be accessed from
    /// the test, and it ticks in real time.
    Thread,
}

pub fn build_app_in(mode: ServerMode, game_dirs: impl IntoIterator<Item = PathBuf>) -> TestApp {
    let game_dirs = game_dirs.into_iter().collect::<Vec<_>>();
    let mut app = App::new();

    app.add_plugins(PakfilePlugin::from_paths(game_dirs.iter().cloned()))
        .add_plugins(MinimalPlugins);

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
    // Every `update` advances exactly one server tick.
    .insert_resource(TimeUpdateStrategy::ManualDuration(TICK));

    let server = match mode {
        ServerMode::SameWorld => {
            app.add_plugins(SeismonServerPlugin);
            app.finish();
            app.cleanup();
            spawn_server(app.world_mut()).id()
        }
        ServerMode::SubApp => {
            let mut server_app = build_server_app(&mut app, |server| {
                server.add_plugins(PakfilePlugin::from_paths(game_dirs));
            });
            server_app.sub_app.insert_resource(TimeUpdateStrategy::ManualDuration(TICK));
            app.finish();
            app.cleanup();
            insert_server_app(&mut app, server_app)
        }
        ServerMode::Thread => {
            let server_app = build_server_app(&mut app, |server| {
                server.add_plugins(PakfilePlugin::from_paths(game_dirs));
            });
            app.finish();
            app.cleanup();
            spawn_server_thread(&mut app, server_app)
        }
    };

    TestApp { app, server, mode }
}

/// An app running a server, with the entity of the server that it runs.
pub struct TestApp {
    pub app: App,
    /// The server entity, in [`TestApp::server_world`].
    pub server: Entity,
    pub mode: ServerMode,
}

impl TestApp {
    /// Queues `cmd` on the server's own console.
    pub fn run_cmd(&mut self, cmd: &str) {
        let cmd = Cmd::parse(cmd).unwrap().into_owned();
        let server = self.server;
        self.server_world_mut().trigger(RunCmd::new(server, cmd));
    }

    /// The world that the server runs in.
    pub fn server_world(&self) -> &World {
        match self.mode {
            ServerMode::SameWorld => self.app.world(),
            ServerMode::SubApp => self.app.sub_app(ServerApp).world(),
            ServerMode::Thread => panic!("The server's world is on another thread"),
        }
    }

    pub fn server_world_mut(&mut self) -> &mut World {
        match self.mode {
            ServerMode::SameWorld => self.app.world_mut(),
            ServerMode::SubApp => self.app.sub_app_mut(ServerApp).world_mut(),
            ServerMode::Thread => panic!("The server's world is on another thread"),
        }
    }
}

impl std::ops::Deref for TestApp {
    type Target = App;

    fn deref(&self) -> &App {
        &self.app
    }
}

impl std::ops::DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

/// Sends `cmd` to the server as client 0, directly into the server's world.
pub fn send(app: &mut TestApp, cmd: ClientCmd) {
    let mut packet = Vec::new();
    cmd.serialize(&mut packet).unwrap();
    app.server_world_mut().write_message(ClientMessage {
        client_id: 0,
        packet: packet.into(),
        kind: MessageKind::Reliable,
    });
}

pub fn string_cmd(app: &mut TestApp, cmd: &str) {
    send(app, ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
}

/// The `id1` directory given by `SEISMON_QUAKE_DIR`.
pub fn quake_dir() -> PathBuf {
    std::env::var_os("SEISMON_QUAKE_DIR").map(PathBuf::from).unwrap_or_else(|| {
        panic!("Set `SEISMON_QUAKE_DIR` to the path of the `id1` directory to run this test")
    })
}

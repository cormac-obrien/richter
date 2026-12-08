//! Helpers shared by the integration tests that run the server headlessly.

// Each test binary uses only some of these.

use std::{path::PathBuf, time::Duration};

use bevy::{
    log::{self, LogPlugin},
    prelude::*,
    time::TimeUpdateStrategy,
};
use bevy_mod_commands::{Cmd, RunCmd};
use bevy_mod_pakfile::PakfilePlugin;
use seismon::{
    common::net::{
        ClientCmd, ClientMessage, ClientPayload, MessageKind, NETQUAKE, ServerCmd,
        ServerCmdDecoder, ServerMessage, ServerPayload,
    },
    server::{
        SeismonServerPlugin,
        app::{ServerApp, build_server_app, insert_server_app},
        parity, spawn_server,
    },
};
use seismon_bsp::{BspLoaderPlugins, config::BspLoaderConfig};

/// The server's tick length and snapshot interval in tests.
pub const TICK: Duration = Duration::from_millis(50);
/// Give up if a level hasn't loaded after this many frames.
pub const MAX_LOAD_FRAMES: usize = 10_000;

#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub fn build_app(quake_dir: PathBuf) -> TestApp {
    build_app_with_dirs([quake_dir])
}

/// Builds the app like [`build_app`], calling `setup` before the app is finished (e.g. to add
/// plugins).
#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub fn build_app_with_setup(quake_dir: PathBuf, setup: impl FnOnce(&mut App)) -> TestApp {
    build_app_in_with_setup(server_mode(), [quake_dir], setup)
}

/// Builds the app with a stack of game directories, the last of which is checked first (and is
/// written to, e.g. by `save`).
///
/// The server runs in the app's world, or in a sub-app of its own if `SEISMON_TEST_SERVER` is
/// `sub-app`.
pub fn build_app_with_dirs(game_dirs: impl IntoIterator<Item = PathBuf>) -> TestApp {
    build_app_in(server_mode(), game_dirs)
}

/// Where the server runs: in the app's world, or in a sub-app of its own if `SEISMON_TEST_SERVER`
/// is `sub-app`.
fn server_mode() -> ServerMode {
    match std::env::var("SEISMON_TEST_SERVER").as_deref() {
        Ok("sub-app") => ServerMode::SubApp,
        Ok("same-world") | Ok("") | Err(_) => ServerMode::SameWorld,
        Ok(other) => panic!("Unknown `SEISMON_TEST_SERVER` {other:?}"),
    }
}

/// Where the test server runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    /// In the app's world.
    SameWorld,
    /// In a sub-app of its own, as with `--listen-server sub-app`. The app's world owns the maps.
    SubApp,
}

pub fn build_app_in(mode: ServerMode, game_dirs: impl IntoIterator<Item = PathBuf>) -> TestApp {
    build_app_in_with_setup(mode, game_dirs, |_| {})
}

fn build_app_in_with_setup(
    mode: ServerMode,
    game_dirs: impl IntoIterator<Item = PathBuf>,
    setup: impl FnOnce(&mut App),
) -> TestApp {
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
    .init_asset::<seismon_bsp::bsp::lighting::AnimatedLighting>()
    .add_plugins(BspLoaderPlugins(BspLoaderConfig { no_bsp_lighting: true, ..default() }))
    // Every `update` advances exactly one server tick.
    .insert_resource(TimeUpdateStrategy::ManualDuration(TICK));
    setup(&mut app);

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
    };

    let mut app = TestApp { app, server, mode };
    // One tick and one snapshot per update, unlike the defaults.
    let secs = TICK.as_secs_f32();
    app.run_cmd(&format!("sv_mintic {secs}"));
    app.run_cmd(&format!("sys_ticrate {secs}"));
    // Lets the tests run with each protocol, encoded or not.
    for (var, cvar) in
        [("SEISMON_TEST_PROTOCOL", "sv_protocol"), ("SEISMON_TEST_SKIPPROTOCOL", "sv_skipprotocol")]
    {
        if let Ok(value) = std::env::var(var) {
            app.run_cmd(&format!("{cvar} {value}"));
        }
    }
    app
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
        let cmd = Cmd::parse(cmd).unwrap();
        let server = self.server;
        self.server_world_mut().trigger(RunCmd::new(server, cmd));
    }

    /// The world that the server runs in.
    pub fn server_world(&self) -> &World {
        match self.mode {
            ServerMode::SameWorld => self.app.world(),
            ServerMode::SubApp => self.app.sub_app(ServerApp).world(),
        }
    }

    pub fn server_world_mut(&mut self) -> &mut World {
        match self.mode {
            ServerMode::SameWorld => self.app.world_mut(),
            ServerMode::SubApp => self.app.sub_app_mut(ServerApp).world_mut(),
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
#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub fn send(app: &mut TestApp, cmd: ClientCmd) {
    app.server_world_mut().write_message(ClientMessage {
        client_id: 0,
        kind: MessageKind::Reliable,
        payload: ClientPayload::Structured([cmd].into()),
    });
}

#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub fn string_cmd(app: &mut TestApp, cmd: &str) {
    send(app, ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
}

/// Decodes the server's messages like a client does, keeping track of the protocol between them.
#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub struct MessageDecoder(ServerCmdDecoder);

#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
impl MessageDecoder {
    /// A decoder for messages from `app`'s server, starting with its current level's protocol.
    pub fn new(app: &TestApp) -> Self {
        Self(ServerCmdDecoder::new(parity::protocol(app.server_world()).unwrap_or(&NETQUAKE)))
    }

    /// Decodes `messages`.
    pub fn decode<'a>(
        &mut self,
        messages: impl IntoIterator<Item = &'a ServerMessage>,
    ) -> Vec<ServerCmd> {
        let mut cmds = Vec::new();
        for msg in messages {
            msg.payload.decode_into(&mut self.0, &mut cmds);
        }
        cmds
    }
}

/// The encoded bytes of `msg`, encoding it with its protocol if it's structured.
#[allow(
    dead_code,
    reason = "This is used in some configurations. Conditionally defining it ties it too closely to its use-sites."
)]
pub fn payload_bytes(msg: &ServerMessage) -> Vec<u8> {
    match &msg.payload {
        ServerPayload::Structured { protocol, buf } => buf.to_bytes(*protocol),
        ServerPayload::Encoded(bytes) => bytes.to_vec(),
    }
}

/// The `id1` directory given by `SEISMON_QUAKE_DIR`.
pub fn quake_dir() -> PathBuf {
    std::env::var_os("SEISMON_QUAKE_DIR").map(PathBuf::from).unwrap_or_else(|| {
        panic!("Set `SEISMON_QUAKE_DIR` to the path of the `id1` directory to run this test")
    })
}

/// The LibreQuake `id1` directory, for the few tests that need something that the shareware data
/// doesn't have.
#[allow(dead_code, reason = "Only some test binaries need LibreQuake")]
pub fn librequake_dir() -> PathBuf {
    std::env::var_os("SEISMON_LIBREQUAKE_DIR").map(PathBuf::from).unwrap_or_else(|| {
        panic!("Set `SEISMON_LIBREQUAKE_DIR` to the path of LibreQuake's `id1` directory to run this test")
    })
}

/// The messages of every `ERROR` event logged in this test binary since it started, from any
/// thread (so tests that run in parallel see each other's errors).
///
/// The first call installs a global `tracing` subscriber that records them. Call this before
/// building the app: `LogPlugin` (with `SEISMON_TEST_LOG`) then fails to install its own, so this
/// one also prints `WARN` and above to stderr in that case.
#[allow(dead_code, reason = "Only some test binaries check logged errors")]
pub fn logged_errors() -> Vec<String> {
    use std::sync::{Mutex, OnceLock};

    use bevy::log::{
        Level,
        tracing::{
            Event, Subscriber,
            field::{Field, Visit},
        },
        tracing_subscriber::{self, Layer, filter::LevelFilter, layer::Context, prelude::*},
    };

    static ERRORS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

    struct Capture;

    impl<S: Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            struct Message(String);
            impl Visit for Message {
                fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }

            if *event.metadata().level() > Level::WARN {
                return;
            }
            let mut message = Message(String::new());
            event.record(&mut message);
            if let Some(errors) = ERRORS.get() {
                errors.lock().unwrap().push(message.0);
            }
        }
    }

    ERRORS.get_or_init(|| {
        let print = std::env::var("SEISMON_TEST_LOG").is_ok_and(|enabled| !enabled.is_empty());
        let subscriber = tracing_subscriber::registry()
            .with(Capture)
            .with(print.then(|| tracing_subscriber::fmt::layer().with_filter(LevelFilter::WARN)));
        bevy::log::tracing::subscriber::set_global_default(subscriber)
            .expect("Nothing else should set the global subscriber before this");
        Mutex::new(Vec::new())
    });
    ERRORS.get().unwrap().lock().unwrap().clone()
}

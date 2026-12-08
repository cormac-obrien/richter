mod alt_texture;
mod blob_shadow;
mod brush_model_lighting;
pub mod commands;
pub mod console;
// TODO: Put this behind a feature flag
pub mod csqc;
mod cvars;
pub mod demo;
mod diagnostics;
pub mod fog;
mod hud;
pub mod input;
mod interpolation;
mod inventory;
pub mod light;
pub mod lightstyle;
mod loading_screen;
pub mod menu;
mod model_instance;
pub mod particles;
mod post_process;
pub mod saves;
pub mod screenshot;
mod server_msg;
mod sky;
pub mod skybox;
pub mod sound;
pub mod state;
pub mod temp_entity;
pub mod text;
pub mod trace;
pub(crate) mod ui;
mod view;

use self::{
    input::SeismonInputPlugin,
    menu::{MenuBodyView, MenuBuilder, MenuView},
    sound::{MixerMessage, SeismonSoundPlugin},
};

use std::{
    collections::VecDeque,
    iter,
    net::ToSocketAddrs,
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    client::{
        console::SeismonConsoleRenderPlugin,
        demo::{Demo, DemoError, DemoLoader, DemoServer},
        hud::{HudIntermission, HudPlugin, IntermissionState, LevelStats},
        interpolation::{InterpolateApp, InterpolationSystems},
        inventory::InventoryPlugin,
        post_process::{ColorShiftPlugin, ColorShiftVars, EmptyContentsShift},
        sound::{MusicPlayer, StartSound, StartStaticSound, StopSound},
        state::ClientState,
        text::Conchars,
    },
    common::{
        self, Template,
        console::{ConsoleOutput, StuffCmds, TextAsset, TextLoader, register_core_commands},
        net::{
            self, BlockingMode, ClientCmd, ClientMessage, ClientPayload, EntityUpdate, FITZQUAKE,
            NETQUAKE, NetError, NetProtocol as _, QSocket, ServerCmd, ServerCmdDecoder,
            ServerMessage, ServerPayload, SignOnStage,
            connect::{CONNECT_PROTOCOL_VERSION, ConnectSocket, Request, Response},
        },
        wad::{Palette, PaletteLoader, QPicLoader, Wad, WadLoader},
    },
};

use bevy::{
    asset::{AssetServer, LoadState},
    camera::visibility::{Layer, RenderLayers},
    ecs::{
        message::MessageCursor,
        system::{Res, ResMut},
    },
    platform::collections::HashSet,
    prelude::*,
    time::{Time, Virtual},
    window::PrimaryWindow,
};
use bevy_billboard::plugin::BillboardPlugin;
use bevy_mod_commands::{
    AsCName, CName, Cmd, CmdTextBuffer, CommandsSystems, ConsoleError, CvarCache,
    CvarCacheExt as _, PendingCommands, RunCmd,
};
use input::InputFocus;
use menu::Menu;
use seismon_bsp::{BspLoaderPlugins, config::BspLoaderConfig};
use seismon_utils::{QAngles, QString};
use serde::Deserialize;
use snafu::Snafu;
use sound::SoundError;
use wgpu::BlendState;

// connections are tried 3 times, see
// https://github.com/id-Software/Quake/blob/master/WinQuake/net_dgrm.c#L1248
const MAX_CONNECT_ATTEMPTS: usize = 3;
// TODO
// const MAX_STATS: usize = 32;

const DEFAULT_SOUND_PACKET_VOLUME: u32 = 255;
const DEFAULT_SOUND_PACKET_ATTENUATION: f32 = 1.0;

pub struct SeismonClientPlugin<
    F = Box<dyn Fn(MenuBuilder) -> anyhow::Result<Menu> + Send + Sync + 'static>,
> {
    pub base_dir: Option<PathBuf>,
    pub game: Option<String>,
    pub main_menu: F,
    /// Called with the client entity after the client's own commands are registered, to add
    /// commands, cvars and queued commands of its own.
    pub configure_client: Box<dyn Fn(&mut EntityWorldMut) + Send + Sync + 'static>,
    /// The client's cvars that a server it hosts (e.g. a listen server) can read and set, as
    /// Quake's listen servers shared their client's cvars. See [`LocalClientReplicatedCvarsWhitelist`].
    ///
    /// We whitelist these values by default, since technically this is incorrect behaviour and
    /// violates Quake's client/server split.
    pub local_client_replicated_cvars_whitelist: &'static [&'static str],
}

/// The local client's state. Holds the client's [`Registry`](bevy_mod_commands::Registry) and
/// the [`PendingCommands`] queue that its console, key bindings and menus run commands on.
#[derive(Component, Debug, Default)]
#[require(input::MouseDelta, saves::LastSave)]
pub struct ClientRoot;

/// Filters QuakeC engine extensions to the client: CSQC and the client's console (see
/// [`SeismonExtensionPlugin::filter`](crate::common::qc::extension::SeismonExtensionPlugin::filter)).
pub type ClientSide = With<ClientRoot>;

/// The names of the client's cvars that a listen server in the same process can get/set on the client entity
/// (see [`SeismonClientPlugin::local_client_replicated_cvars_whitelist`]). Whatever runs the server keeps the server's
/// copy of these up to date.
#[derive(Component, Debug, Clone, Default)]
pub struct LocalClientReplicatedCvarsWhitelist(pub &'static [&'static str]);

/// A listen server in the same process as the client.
///
/// Whatever runs the server (e.g. [`SeismonListenServerPlugin`](crate::listen::SeismonListenServerPlugin))
/// inserts this, passes on the [`ForwardToServer`]s sent to it, and keeps this up to date from
/// the server's replies.
#[derive(Component, Debug, Default)]
pub struct LocalServer {
    /// How many commands the client has sent to the server.
    sent: u64,
    /// How many of those the server has run.
    handled: u64,
    /// Whether the server is running or loading a level.
    active: bool,
    /// The server's commands, cvars and aliases.
    commands: HashSet<CName>,
}

impl LocalServer {
    /// Whether the server is running or loading a level, as of the commands it has handled.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Whether the server has yet to run some of the commands that the client sent it.
    pub fn is_busy(&self) -> bool {
        self.handled < self.sent
    }

    pub fn has_command(&self, name: impl AsCName) -> bool {
        self.commands.contains(&*name.as_cname())
    }

    pub fn commands(&self) -> impl Iterator<Item = &CName> + Clone {
        self.commands.iter()
    }

    pub(crate) fn record_sent(&mut self) {
        self.sent += 1;
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// Records that the server has run `count` of the commands sent to it.
    pub fn set_handled(&mut self, count: u64) {
        self.handled = count;
    }

    pub fn set_commands(&mut self, commands: impl IntoIterator<Item = CName>) {
        self.commands = commands.into_iter().collect();
    }
}

/// Runs commands on the local client's [`PendingCommands`].
// TODO: Take the client from context once client state is per-entity.
#[derive(bevy::ecs::system::SystemParam)]
pub struct ClientCommands<'w, 's> {
    client: Single<'w, 's, Entity, With<ClientRoot>>,
    commands: Commands<'w, 's>,
}

impl ClientCommands<'_, '_> {
    /// The client entity that these commands run on.
    pub fn client(&self) -> Entity {
        *self.client
    }

    pub fn write(&mut self, cmd: Cmd) {
        let client = *self.client;
        self.commands.trigger(RunCmd::new(client, cmd));
    }

    pub fn write_batch(&mut self, cmds: impl IntoIterator<Item = Cmd>) {
        for cmd in cmds {
            self.write(cmd);
        }
    }
}

fn build_default(builder: MenuBuilder) -> anyhow::Result<Menu> {
    Ok(builder.build(MenuView {
        draw_plaque: true,
        title_path: "gfx/ttl_main.lmp".into(),
        body: MenuBodyView::Predefined { path: "gfx/mainmenu.lmp".into() },
    }))
}

impl Default for SeismonClientPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SeismonClientPlugin {
    pub fn new() -> Self {
        Self {
            base_dir: None,
            game: None,
            main_menu: Box::new(build_default),
            configure_client: Box::new(|_| {}),
            local_client_replicated_cvars_whitelist: &[],
        }
    }
}

#[derive(Default, Clone)]
pub struct CameraTemplates {
    /// The camera used to render the world
    pub world: Option<Entity>,
    /// The camera used to render the viewmodel and HUD
    pub overlay: Option<Entity>,
}

#[derive(Clone, Resource)]
pub struct SeismonGameSettings {
    pub base_dir: PathBuf,
    pub game: Option<String>,
    pub camera_templates: CameraTemplates,
    default_world_camera_template: Entity,
    default_overlay_camera_template: Entity,
}

/// The default set of components for the camera used to render the world.
pub fn default_world_camera() -> impl Bundle {
    (
        Name::new("World Camera"),
        Camera3d::default(),
        // Needed by blob shadows, which darken the surfaces found in the depth prepass.
        bevy::core_pipeline::prepass::DepthPrepass,
        Projection::Perspective(PerspectiveProjection { fov: 90_f32.to_radians(), ..default() }),
        Transform::from_translation(Vec3::new(0.0, 0.0, 22.0)).with_rotation(Quat::from_euler(
            EulerRot::XYZ,
            std::f32::consts::FRAC_PI_2,
            -std::f32::consts::FRAC_PI_2,
            0.,
        )),
        Visibility::Visible,
        Template,
    )
}

/// Parses and applies this frame's server messages, which spawn and despawn entities (e.g. the
/// view's cameras and the worldspawn), then follows the server's time. Needs to be run before
/// anything that queries those entities, otherwise they'll crash when trying to run commands
/// (as the entities will be despawned after querying but before commands are applied)
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ServerMessageSystems;

pub const OVERLAY_RENDER_LAYER: Layer = 1;

/// The camera rendering a view of the world, as opposed to its overlay camera (which has render
/// layers) and its screenshot camera.
pub(crate) type WorldCameraFilter = (
    With<Camera3d>,
    With<systems::frame::ViewFor>,
    Without<bevy::camera::visibility::RenderLayers>,
    Without<screenshot::ScreenshotCamera>,
);

/// The default set of components for the camera used to render the viewmodel and UI.
pub fn default_overlay_camera() -> impl Bundle {
    (
        Name::new("Overlay Camera"),
        Camera3d::default(),
        Camera2d,
        Camera {
            order: 1,
            clear_color: ClearColorConfig::Custom(Color::srgba(0., 0., 0., 0.)),
            output_mode: bevy::camera::CameraOutputMode::Write {
                blend_state: Some(BlendState::ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            ..Default::default()
        },
        IsDefaultUiCamera,
        RenderLayers::layer(OVERLAY_RENDER_LAYER),
        // Approximated from Source engine default FoV
        Projection::Perspective(PerspectiveProjection { fov: 54_f32.to_radians(), ..default() }),
        Visibility::Visible,
        Template,
    )
}

fn bsp_loader_config() -> BspLoaderConfig {
    let config = sky::configure_sky(Default::default());
    // Irradiance volumes are baked from the same light as the lightmaps, so they need the same
    // scale for models to match the walls around them.
    let default_irradiance_volume_intensity =
        config.lightmap_exposure.unwrap_or_else(|| StandardMaterial::default().lightmap_exposure);
    BspLoaderConfig { default_irradiance_volume_intensity, ..config }
}

#[derive(Deserialize, Clone, Copy, Debug)]
struct LightGridVars {
    /// Whether models are lit by the map's light grid, if it has one (0: off, 1: on).
    r_lightgrids: f32,
}

/// Lights models with flat light when the map has no light grid, or when `r_lightgrids` is
/// off, as they would otherwise be unlit.
fn update_model_flat_lighting(
    client: Single<(&bevy_mod_commands::Registry, &CvarCache<LightGridVars>), With<ClientRoot>>,
    // Items' own light grids only light the item, not the map.
    volumes: Query<
        (),
        (With<bevy::light::IrradianceVolume>, Without<brush_model_lighting::ItemLightProbe>),
    >,
    mut flat: ResMut<bevy_mod_mdl::MdlFlatLighting>,
) {
    let (registry, vars) = *client;
    let use_light_grids = match vars.read(registry) {
        Ok(vars) => vars.r_lightgrids != 0.,
        Err(e) => {
            error!("Could not read light grid cvars: {e}");
            true
        }
    };

    flat.set_if_neq(bevy_mod_mdl::MdlFlatLighting {
        enabled: !use_light_grids || volumes.is_empty(),
    });
}

#[derive(States, Default, Debug, Clone, PartialEq, Eq, Hash, Reflect)]
enum ClientGameState {
    #[default]
    Disconnected,
    WaitForServer,
    Loading,
    InGame,
}

impl<F> Plugin for SeismonClientPlugin<F>
where
    F: Fn(MenuBuilder) -> anyhow::Result<Menu> + Clone + Send + Sync + 'static,
{
    fn build(&self, app: &mut bevy::prelude::App) {
        if let Ok(menu) = (self.main_menu)(MenuBuilder::new(app.world_mut())) {
            app.insert_resource(menu);
        }

        let base_dir = self.base_dir.clone().unwrap_or_else(common::default_base_dir);

        // The binary is expected to have checked this already (see `check_game_dirs`), but don't
        // kill the process from inside a plugin if it hasn't.
        if let Err(e) = check_game_dirs(&base_dir, self.game.as_deref()) {
            warn!("{e}");
        }

        let default_world_camera_template = app.world_mut().spawn(default_world_camera()).id();
        let default_overlay_camera_template = app.world_mut().spawn(default_overlay_camera()).id();

        app.register_disabling_component::<Template>();

        saves::build(app);
        screenshot::build(app);

        let app = app
            .init_asset::<Palette>()
            .init_asset::<Wad>()
            .init_asset::<TextAsset>()
            .init_asset_loader::<QPicLoader>()
            .init_asset_loader::<PaletteLoader>()
            .init_asset_loader::<WadLoader>()
            // TODO: We need to do this here to prevent the server and client from both trying to register it,
            // but realistically we need a better solution. The client is the main focus for now, so we'll put
            // it here, but eventually we'll need to fix it. We should be able to run the client without the
            // server and vice versa. Maybe something like `SeismonCorePlugin` which gets added to the app
            // before `SeismonClientPlugin`?
            .init_asset_loader::<TextLoader>()
            .interpolate_component::<Transform, Virtual>()
            .insert_resource(SeismonGameSettings {
                base_dir,
                game: self.game.clone(),
                camera_templates: Default::default(),
                default_world_camera_template,
                default_overlay_camera_template,
            })
            .init_state::<ClientGameState>()
            .init_state::<SignOn>()
            .init_resource::<Conchars>()
            .init_resource::<InputHistory>()
            .init_resource::<MusicPlayer>()
            .init_resource::<DemoQueue>()
            .init_asset::<Demo>()
            .init_asset_loader::<DemoLoader>()
            .add_message::<ServerCmd>()
            .add_message::<Disconnect>()
            .add_message::<NewConnection>()
            .add_message::<ServerMessage>()
            .add_message::<ClientMessage>()
            .add_message::<Impulse>()
            // TODO: Extract to HUD plugin
            .add_observer(observers::apply_render_layers_to_children)
            .add_observer(observers::disable_late_instances)
            .add_systems(Startup, self::loading_screen::init_loading_screen)
            .add_systems(
                Last,
                (
                    self::loading_screen::update_loading_screen_visible,
                    self::loading_screen::update_disconnected_camera,
                )
                    .run_if(state_changed::<ClientGameState>),
            )
            .add_systems(
                PreUpdate,
                (systems::disconnect.run_if(resource_exists::<Connection>), systems::connect)
                    .chain()
                    .run_if(on_message::<Disconnect>.or_else(on_message::<NewConnection>))
                    .before(CommandsSystems),
            )
            .add_systems(
                PreUpdate,
                systems::wait_for_load.run_if(in_state(ClientGameState::Loading)),
            )
            .add_systems(
                PreUpdate,
                systems::process_network_messages
                    .pipe(|In(res), mut commands: Commands| {
                        if let Err(e) = res {
                            error!("Error handling frame: {}", e);
                            commands.write_message(Disconnect);
                        }
                    })
                    .run_if(resource_exists::<QSocket>)
                    // Send this frame's move this frame.
                    .after(SendInputSystems),
            )
            .add_systems(
                Update,
                (
                    systems::frame::parse_server_message
                        .pipe(systems::frame::execute_server_msg)
                        .pipe(systems::frame::advance_frame)
                        .pipe(systems::frame::end_frame)
                        .pipe(|In(res), mut commands: Commands| {
                            if let Err(e) = res {
                                error!("Error handling frame: {e}");
                                commands.write_message(Disconnect);
                            }
                        }),
                    systems::follow_server_time,
                )
                    .chain()
                    .in_set(ServerMessageSystems)
                    .run_if(connecting_or_in_game()),
            )
            // Interpolate towards the messages that just arrived, at the time chosen for them.
            .configure_sets(Update, InterpolationSystems.after(systems::follow_server_time))
            .add_systems(
                // After this frame's input and commands, and before the server ticks.
                PreUpdate,
                systems::send_input_to_server
                    .pipe(|In(res)| {
                        if let Err(e) = res {
                            error!("Error handling input: {e}");
                        }
                    })
                    .in_set(SendInputSystems)
                    .after(CommandsSystems)
                    .run_if(connecting_or_in_game()),
            )
            .add_systems(
                // After server messages (in `Update`) so a style change shows up the same frame.
                PostUpdate,
                lightstyle::sync_lightstyles,
            )
            .add_systems(
                // After server messages (in `Update`) so a pressed button changes texture the same frame.
                PostUpdate,
                alt_texture::apply_alternate_textures,
            )
            .add_systems(
                Update,
                systems::lock_cursor.run_if(state_changed::<InputFocus>.or_else(
                    |changed: Query<
                        (),
                        (With<ClientRoot>, Changed<bevy_mod_commands::Registry>),
                    >| { !changed.is_empty() },
                )),
            )
            .add_systems(
                PostUpdate,
                systems::apply_local_view_angles
                    .run_if(resource_exists::<Connection>)
                    .before(TransformSystems::Propagate),
            )
            .add_systems(
                PostUpdate,
                (view::apply_view_effects, view::apply_refdef)
                    .chain()
                    .after(systems::apply_local_view_angles)
                    .before(TransformSystems::Propagate),
            )
            .add_systems(
                PostUpdate,
                systems::handle_signon
                    .pipe(|In(res)| {
                        if let Err(e) = res {
                            error!("Error handling signon: {e}");
                        }
                    })
                    .run_if(resource_exists::<Connection>.and_then(state_changed::<SignOn>)),
            )
            .add_systems(
                PostUpdate,
                systems::enter_game.run_if(
                    state_changed::<ClientGameState>.and_then(in_state(ClientGameState::InGame)),
                ),
            )
            .add_plugins(bevy_mod_atlas_text::AtlasTextPlugin)
            .add_plugins(HudPlugin::default())
            .add_plugins(ui::UiPlugin)
            .add_plugins(menu::render::MenuRenderPlugin)
            .add_plugins(ColorShiftPlugin::default())
            .add_plugins(SeismonConsoleRenderPlugin)
            .add_plugins(diagnostics::DiagnosticsDisplayPlugin)
            .add_plugins(SeismonSoundPlugin)
            .add_plugins(SeismonInputPlugin)
            .add_plugins(InventoryPlugin::default())
            .add_plugins(particles::ParticlesPlugin)
            .add_plugins(temp_entity::TempEntityPlugin)
            .add_plugins(csqc::CsqcPlugin)
            .add_plugins(BspLoaderPlugins(bsp_loader_config()))
            // Quake has no ambient light: unlit areas are dark, and models are lit by the map's
            // irradiance volume, or by flat light if it has none.
            .insert_resource(GlobalAmbientLight::NONE)
            .add_systems(Update, update_model_flat_lighting.after(ServerMessageSystems))
            .add_plugins(sky::SkyPlugin)
            .add_plugins(model_instance::ModelInstancePlugin)
            .add_plugins(blob_shadow::BlobShadowPlugin)
            .add_plugins(brush_model_lighting::BrushModelLightingPlugin)
            .add_plugins(fog::FogPlugin)
            .add_plugins(skybox::SkyboxPlugin)
            .add_plugins(BillboardPlugin);

        // Before the client is spawned below.
        app.cache_cvars::<ClientRoot, MoveVars>()
            .cache_cvars::<ClientRoot, view::MouseVars>()
            .cache_cvars::<ClientRoot, view::BobVars>()
            .cache_cvars::<ClientRoot, view::RollVars>()
            .cache_cvars::<ClientRoot, view::KickVars>()
            .cache_cvars::<ClientRoot, view::IdleVars>()
            .cache_cvars::<ClientRoot, ColorShiftVars>()
            .cache_cvars::<ClientRoot, skybox::SkyVars>()
            .cache_cvars::<ClientRoot, blob_shadow::ShadowVars>()
            .cache_cvars::<ClientRoot, LightGridVars>();

        let mut client = app.world_mut().spawn((
            ClientRoot,
            PendingCommands::new(),
            StuffCmds::default(),
            EmptyContentsShift::default(),
            LocalClientReplicatedCvarsWhitelist(self.local_client_replicated_cvars_whitelist),
            Name::new("Client"),
        ));
        register_core_commands(&mut client);
        cvars::register_cvars(&mut client);
        commands::register_commands(&mut client);
        fog::register_commands(&mut client);
        skybox::register_commands(&mut client);
        input::commands::register_commands(&mut client);
        (self.configure_client)(&mut client);
    }
}

/// A game directory needed by [`SeismonClientPlugin`] is missing.
#[derive(Snafu, Debug)]
#[snafu(display(
    "`{game}/` directory does not exist in `{}`! Use the `--base-dir` option with the name of the \
     directory which contains `{game}/`.",
    base_dir.display()
))]
pub struct MissingGameDirError {
    base_dir: PathBuf,
    game: String,
}

/// Checks that `base_dir` contains `id1/` and, if given, `game/`.
pub fn check_game_dirs(base_dir: &Path, game: Option<&str>) -> Result<(), MissingGameDirError> {
    for game in iter::once("id1").chain(game) {
        if !base_dir.join(game).is_dir() {
            return Err(MissingGameDirError {
                base_dir: base_dir.to_owned(),
                game: game.to_owned(),
            });
        }
    }

    Ok(())
}

#[derive(Snafu, Debug)]
pub enum ClientError {
    #[snafu(display("Connection rejected: {message}"))]
    ConnectionRejected { message: String },
    #[snafu(context(false), display("Couldn't read cvar value: {source}"))]
    Cvar { source: ConsoleError },
    #[snafu(display("Server sent an invalid port number ({port})"))]
    InvalidConnectPort { port: i32 },
    #[snafu(display("Server sent an invalid connect response"))]
    InvalidConnectResponse,
    #[snafu(display("Invalid server address"))]
    InvalidServerAddress,
    #[snafu(display("No response from server"))]
    NoResponse,
    #[snafu(display("Unrecognized protocol: {version}"))]
    UnrecognizedProtocol { version: i32 },
    #[snafu(display("Client is not connected"))]
    NotConnected,
    #[snafu(display("Client has already signed on"))]
    AlreadySignedOn,
    #[snafu(display("No client with ID {id}"))]
    NoSuchClient { id: usize },
    #[snafu(display("No player with ID {id}"))]
    NoSuchPlayer { id: usize },
    #[snafu(display("No entity with ID {id}"))]
    NoSuchEntity { id: usize },
    #[snafu(display("Null entity access"))]
    NullEntity,
    #[snafu(display("Entity already exists: {id}"))]
    EntityExists { id: usize },
    #[snafu(display("Invalid view entity: {id}"))]
    InvalidViewEntity { id: usize },
    #[snafu(display("Too many static entities"))]
    TooManyStaticEntities,
    #[snafu(display("No such lightmap animation: {id}"))]
    NoSuchLightmapAnimation { id: usize },
    // TODO: wrap PlayError
    #[snafu(display("Failed to open audio output stream"))]
    OutputStream,
    #[snafu(context(false), display("Demo server error: {source}"))]
    DemoServer { source: DemoError },
    #[snafu(context(false), display("Network error: {source}"))]
    Network { source: NetError },
    #[snafu(context(false), display("Failed to load sound: {source}"))]
    Sound { source: SoundError },
}

#[derive(Deserialize, Copy, Clone, Debug)]
pub struct MoveVars {
    #[serde(rename(deserialize = "cl_sidespeed"))]
    cl_sidespeed: f32,
    #[serde(rename(deserialize = "cl_upspeed"))]
    cl_upspeed: f32,
    #[serde(rename(deserialize = "cl_forwardspeed"))]
    cl_forwardspeed: f32,
    #[serde(rename(deserialize = "cl_backspeed"))]
    cl_backspeed: f32,
    #[serde(rename(deserialize = "cl_movespeedkey"))]
    cl_movespeedkey: f32,
}

#[derive(Clone, Debug)]
pub enum IntermissionKind {
    Intermission,
    Finale { text: QString },
    Cutscene { text: QString },
}

/// Indicates to the client what should be done with the current connection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ConnectionStatus {
    /// Maintain the connection.
    Maintain,

    /// Disconnect from the server or demo server.
    Disconnect,

    /// Play the next demo in the demo queue.
    NextDemo,
}

/// Indicates the state of an active connection.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ConnectionStage {
    /// The client is in the sign-on process.
    SignOn(SignOnStage),

    /// The client is fully connected.
    Connected,
}

/// Possible targets that a client can be connected to.
///
/// > TODO: These should be two different resources so we can switch the systems based on
/// > which exists.
enum ConnectionTarget {
    /// A regular Quake server.
    Server {
        /// The socket used to communicate with the server.
        reader: MessageCursor<ServerMessage>,

        /// Commands from the server that haven't been executed yet.
        pending: Vec<ServerCmd>,

        /// Decodes the server's messages. Its protocol is the one negotiated with the server.
        decoder: ServerCmdDecoder,

        /// Commands to send to the server at the end of the frame.
        compose: Vec<ClientCmd>,

        /// How far we are through the sign-on process.
        stage: ConnectionStage,
    },

    /// A demo server.
    Demo {
        server: DemoServer,
        /// Decodes the demo's messages, which start in NetQuake's protocol until the demo says
        /// otherwise.
        decoder: ServerCmdDecoder,
    },
}

#[derive(Debug, Clone)]
struct ServerUpdate<T = ServerCmd> {
    message: T,
    angles: Option<QAngles>,
    track_override: Option<u32>,
}

impl ServerUpdate {
    /// Override angles for view entity and CD track, for demos.
    fn into_cmd(self, view_id: Option<u32>) -> ServerCmd {
        match self.message {
            ServerCmd::CdTrack { track, loop_ } => {
                ServerCmd::CdTrack { track: self.track_override.unwrap_or(track), loop_ }
            }
            ServerCmd::SetAngle { angles } => {
                ServerCmd::SetAngle { angles: self.angles.unwrap_or(angles) }
            }
            ServerCmd::FastUpdate(entity_update) => {
                if Some(entity_update.ent_id) == view_id
                    && let Some(angles) = self.angles
                {
                    ServerCmd::FastUpdate(EntityUpdate {
                        pitch: Some(angles.pitch_deg),
                        roll: Some(angles.roll_deg),
                        yaw: Some(angles.yaw_deg),
                        no_lerp: false,
                        ..entity_update
                    })
                } else {
                    ServerCmd::FastUpdate(entity_update)
                }
            }
            other => other,
        }
    }
}

// TODO: `Result<Result<..>>` is ugly here.
type RecvResult = Result<Result<ServerUpdate<Vec<ServerCmd>>, ConnectionStatus>, ClientError>;

impl ConnectionTarget {
    fn recv(&mut self, assets: &AssetServer, demos: &Assets<Demo>) -> RecvResult {
        match self {
            Self::Server { pending, .. } => Ok(Ok(ServerUpdate {
                message: std::mem::take(pending),
                angles: None,
                track_override: None,
            })),
            Self::Demo { server: demo_srv, decoder } => {
                match assets.load_state(demo_srv.demo()) {
                    LoadState::Loaded => {}
                    LoadState::Loading => return Ok(Err(ConnectionStatus::Maintain)),
                    LoadState::NotLoaded => return Ok(Err(ConnectionStatus::NextDemo)),
                    LoadState::Failed(err) => {
                        return Err(DemoError::from(err).into());
                    }
                };

                let msg_view = match demo_srv.next_msg(demos) {
                    Some(v) => v,
                    None => {
                        // if there are no commands left in the demo, play
                        // the next demo if there is one
                        return Ok(Err(ConnectionStatus::NextDemo));
                    }
                };

                let mut message = Vec::new();
                if let Err(e) = decoder.decode_all(msg_view.message, &mut message) {
                    error!("Malformed demo message: {e}");
                }

                Ok(Ok(ServerUpdate {
                    message,
                    angles: Some(msg_view.view_angles),
                    track_override: msg_view.track_override,
                }))
            }
        }
    }
}

/// A move command that was sent to the server, as CSQC's `input_*` globals see it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputFrame {
    /// The number of this command, counting from 1 (`clientcommandframe`).
    pub sequence: u32,
    /// How long the command is for, in seconds (`input_timelength`).
    pub timelength: f32,
    /// The view angles in degrees (`input_angles`: pitch, yaw, roll).
    pub angles: Vec3,
    /// The forward, side and up movement (`input_movevalues`).
    pub movevalues: Vec3,
    /// The buttons (`input_buttons`): 1 is attack, 2 is jump and 4 is use.
    pub buttons: u32,
    /// The impulse (`input_impulse`).
    pub impulse: u32,
}

/// The move commands that have been sent to the server, most recent last, for CSQC's
/// `getinputstate`.
#[derive(Resource, Debug, Default)]
pub struct InputHistory {
    frames: VecDeque<InputFrame>,
    /// The sequence number of the last command (0 before any are sent).
    last_sequence: u32,
}

impl InputHistory {
    /// How many commands are kept.
    pub const LEN: usize = 128;

    /// Records a command that is being sent, returning its sequence number.
    pub fn push(&mut self, mut frame: InputFrame) -> u32 {
        self.last_sequence += 1;
        frame.sequence = self.last_sequence;
        if self.frames.len() == Self::LEN {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
        self.last_sequence
    }

    /// The sequence number of the last command sent.
    pub fn last_sequence(&self) -> u32 {
        self.last_sequence
    }

    /// The command with sequence number `sequence`, if it is still kept.
    pub fn get(&self, sequence: u32) -> Option<&InputFrame> {
        let first = self.frames.front()?.sequence;
        self.frames.get(sequence.checked_sub(first)? as usize)
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct ClientVars<'a> {
    #[serde(rename(deserialize = "_cl_name"))]
    pub name: &'a str,
    #[serde(rename(deserialize = "_cl_color"))]
    pub color: u8,
}

/// A connection to a game server of some kind.
///
/// The exact nature of the connected server is specified by [`ConnectionKind`].
#[derive(Resource)]
pub struct Connection {
    client_state: Option<ClientState>,
    target: ConnectionTarget,
    /// The server time of the message before the last, like Quake's `cl.mtime[1]`.
    prev_msg_time: Duration,
    /// The server time of the last message, like Quake's `cl.mtime[0]`.
    last_msg_time: Duration,
    connected: bool,
    /// `svc_stufftext` text that doesn't end in a newline yet, as QuakeC often sends one command
    /// over several `stuffcmd` calls.
    stuff_text: CmdTextBuffer,
}

#[derive(Message)]
pub enum NewConnection {
    Demo(Handle<Demo>),
    Server(Option<Box<QSocket>>, ConnectionStage),
}

impl NewConnection {
    fn socket(&self) -> Option<&QSocket> {
        match self {
            NewConnection::Server(Some(qsocket), _) => Some(qsocket),
            _ => None,
        }
    }
}

#[derive(Message)]
pub struct Disconnect;

impl From<&NewConnection> for Connection {
    fn from(value: &NewConnection) -> Self {
        match value {
            NewConnection::Server(_, connection_state) => Connection {
                target: ConnectionTarget::Server {
                    reader: default(),
                    pending: default(),
                    // NetQuake-family servers announce their protocol in `svc_serverinfo`.
                    decoder: ServerCmdDecoder::new(&NETQUAKE),
                    compose: default(),
                    stage: *connection_state,
                },
                client_state: default(),
                prev_msg_time: Duration::ZERO,
                last_msg_time: Duration::ZERO,
                connected: false,
                stuff_text: default(),
            },
            NewConnection::Demo(demo) => Connection {
                target: ConnectionTarget::Demo {
                    server: demo.clone().into(),
                    decoder: ServerCmdDecoder::new(&NETQUAKE),
                },
                client_state: default(),
                prev_msg_time: Duration::ZERO,
                last_msg_time: Duration::ZERO,
                connected: false,
                stuff_text: default(),
            },
        }
    }
}

impl Connection {
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Whether this is a demo being played back rather than a server.
    pub fn is_demo(&self) -> bool {
        matches!(self.target, ConnectionTarget::Demo { .. })
    }

    /// The state of the current level, if there is one.
    pub fn client_state(&self) -> Option<&ClientState> {
        self.client_state.as_ref()
    }

    /// The state of the current level, if there is one.
    pub fn client_state_mut(&mut self) -> Option<&mut ClientState> {
        self.client_state.as_mut()
    }

    fn handle_signon(
        &mut self,
        new_stage: SignOnStage,
        client_vars: &ClientVars,
    ) -> Result<(), ClientError> {
        use SignOnStage as S;

        if new_stage == S::Done {
            self.connected = true;
        }

        let ConnectionTarget::Server { compose, stage: stage @ ConnectionStage::SignOn(_), .. } =
            &mut self.target
        else {
            return Ok(());
        };

        match new_stage {
            S::Not => (), // TODO this is an error (invalid value)
            S::Prespawn => {
                compose.push(ClientCmd::StringCmd { cmd: "prespawn".into() });
            }
            S::ClientInfo => {
                // TODO: fill in client info here
                compose.push(ClientCmd::StringCmd {
                    cmd: format!("name \"{}\"\n", client_vars.name).into(),
                });
                compose.push(ClientCmd::StringCmd {
                    cmd: format!(
                        "color {} {}",
                        client_vars.color >> 4,
                        client_vars.color & ((1 << 4) - 1)
                    )
                    .into(),
                });
                compose.push(ClientCmd::StringCmd {
                    // TODO: need default spawn parameters?
                    cmd: "spawn".into(),
                });
            }
            S::Begin => {
                compose.push(ClientCmd::StringCmd { cmd: "begin".into() });
            }
            S::Done => {
                debug!("SignOn complete");
            }
        }

        *stage = match new_stage {
            // TODO proper error
            S::Not => panic!("SignOnStage::Not in handle_signon"),
            // still signing on, advance to the new stage
            S::Prespawn | S::ClientInfo | S::Begin => ConnectionStage::SignOn(new_stage),

            // finished signing on, build world renderer
            S::Done => ConnectionStage::Connected,
        };

        Ok(())
    }
}

#[derive(Resource, Clone)]
pub struct DemoQueue {
    values: Vec<String>,
    indices: iter::Peekable<iter::Cycle<Range<usize>>>,
}

impl Default for DemoQueue {
    fn default() -> Self {
        Self::new(default())
    }
}

impl DemoQueue {
    pub fn new(inner: Vec<String>) -> Self {
        let range = (0..inner.len()).cycle().peekable();
        Self { values: inner, indices: range }
    }

    pub fn next_demo(&mut self) -> Option<&str> {
        self.indices.next().map(|i| &self.values[i][..])
    }

    pub fn index(&mut self) -> Option<usize> {
        self.indices.peek().copied()
    }

    pub fn reset(&mut self) {
        self.indices = (0..self.values.len()).cycle().peekable();
    }
}

fn connect<A>(server_addrs: A) -> Result<(QSocket, ConnectionStage), ClientError>
where
    A: ToSocketAddrs,
{
    let mut con_sock = ConnectSocket::bind("0.0.0.0:0")?;
    let server_addr = match server_addrs.to_socket_addrs() {
        Ok(ref mut a) => a.next().ok_or(ClientError::InvalidServerAddress),
        Err(_) => InvalidServerAddressSnafu.fail(),
    }?;

    let mut response = None;

    for attempt in 0..MAX_CONNECT_ATTEMPTS {
        println!("Connecting...(attempt {} of {})", attempt + 1, MAX_CONNECT_ATTEMPTS);
        con_sock.send_request(
            Request::connect(net::GAME_NAME, CONNECT_PROTOCOL_VERSION),
            server_addr,
        )?;

        // TODO: get rid of magic constant (2.5 seconds wait time for response)
        match con_sock.recv_response(Some(Duration::from_millis(2500))) {
            Err(err) => {
                match err {
                    // if the message is invalid, log it but don't quit
                    // TODO: this should probably disconnect
                    err @ NetError::InvalidData { .. } => error!("{}", err),

                    // other errors are fatal
                    e => return Err(e.into()),
                }
            }

            Ok(opt) => {
                if let Some((resp, remote)) = opt {
                    // if this response came from the right server, we're done
                    if remote == server_addr {
                        response = Some(resp);
                        break;
                    }
                }
            }
        }
    }

    let port = match response.ok_or(ClientError::NoResponse)? {
        Response::Accept(accept) => {
            // validate port number
            if accept.port < 0 || accept.port >= u16::MAX as i32 {
                InvalidConnectPortSnafu { port: accept.port }.fail()?;
            }

            debug!("Connection accepted on port {}", accept.port);
            accept.port as u16
        }

        // our request was rejected.
        Response::Reject(reject) => {
            ConnectionRejectedSnafu { message: reject.message.into_string() }.fail()?
        }

        // the server sent back a response that doesn't make sense here (i.e. something other
        // than an Accept or Reject).
        _ => InvalidConnectResponseSnafu.fail()?,
    };

    let mut new_addr = server_addr;
    new_addr.set_port(port);

    // we're done with the connection socket, so turn it into a QSocket with the new address
    // FitzQuake's limits are a superset of NetQuake's.
    let qsock = con_sock.into_qsocket(new_addr, FITZQUAKE.limits());

    Ok((qsock, ConnectionStage::SignOn(SignOnStage::Prespawn)))
}

#[derive(Message)]
pub struct Impulse(pub u8);

#[derive(States, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct SignOn(pub SignOnStage);

mod observers {
    use bevy::{
        camera::visibility::RenderLayers,
        ecs::{
            entity_disabling::Disabled,
            hierarchy::Children,
            observer::On,
            query::{With, Without},
            system::{Commands, Query},
        },
        transform::components::Transform,
        world_serialization::WorldInstanceReady,
    };

    // Somewhat hacky, but applies the `RenderLayers` of a parent entity to its children from a scene
    pub fn apply_render_layers_to_children(
        trigger: On<WorldInstanceReady>,
        mut commands: Commands,
        children: Query<&Children>,
        transforms: Query<&Transform, Without<RenderLayers>>,
        query: Query<&RenderLayers>,
    ) {
        let Ok(render_layers) = query.get(trigger.entity) else {
            return;
        };
        children.iter_descendants(trigger.entity).for_each(|entity| {
            if transforms.contains(entity) {
                commands.entity(entity).insert(render_layers.clone());
            }
        });
    }

    /// Disables a scene that only became ready after its entity was disabled, which only disabled
    /// the children that it had then.
    pub fn disable_late_instances(
        trigger: On<WorldInstanceReady>,
        mut commands: Commands,
        disabled: Query<(), With<Disabled>>,
    ) {
        if disabled.contains(trigger.entity) {
            commands.entity(trigger.entity).insert_recursive::<Children>(Disabled);
        }
    }
}

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
struct SendInputSystems;

fn connecting_or_in_game() -> impl SystemCondition<()> {
    resource_exists::<Connection>.and_then(
        in_state(ClientGameState::WaitForServer).or_else(in_state(ClientGameState::InGame)),
    )
}

mod systems {
    use bevy::window::{CursorGrabMode, CursorOptions};
    use common::net::MessageKind;
    use seismon_bsp::bsp::Bsp;

    use crate::{
        client::{input::MouseDelta, state::Worldspawn, view::MouseVars},
        common::net::ButtonFlags,
    };

    use bevy_mod_commands::Registry;

    use super::*;

    pub fn enter_game(
        mut visibility: Query<&mut Visibility>,
        mut time: ResMut<Time<Virtual>>,
        conn: Res<Connection>,
    ) {
        let Some(state) = &conn.client_state else {
            return;
        };

        let max_delta = time.max_delta();
        *time = Time::from_max_delta(max_delta);
        time.advance_to(conn.last_msg_time.saturating_sub(max_delta));

        #[cfg(feature = "dev-tools")]
        time.pause();

        *visibility.get_mut(state.worldspawn).unwrap() = Visibility::Visible;
    }

    /// The longest that the client interpolates between two messages from a server, like Quake's
    /// `CL_LerpPoint`.
    const MAX_LERP: Duration = Duration::from_millis(100);

    /// Keeps the client's time between the last two messages from a server, so that entities are
    /// interpolated between them, like Quake's `CL_LerpPoint`. The server keeps its own time, so
    /// the client follows it rather than waiting for it, as it does for a demo.
    ///
    /// Time can't go backwards, so if the client gets ahead of the last message, its time stops
    /// until the next one arrives. Interpolation shows the last message's state meanwhile, as
    /// Quake's does when it clamps its time.
    pub fn follow_server_time(
        mut time: ResMut<Time<Virtual>>,
        conn: Res<Connection>,
        state: Res<State<ClientGameState>>,
    ) {
        let following = matches!(conn.target, ConnectionTarget::Server { .. })
            && *state.get() == ClientGameState::InGame;
        if !following {
            // Undo any stop, so that e.g. loading the next level or playing a demo isn't stuck.
            if time.relative_speed() == 0. {
                time.set_relative_speed(1.);
            }
            return;
        }

        if time.is_paused() {
            return;
        }

        let last = conn.last_msg_time;
        let prev = conn.prev_msg_time.max(last.saturating_sub(MAX_LERP));
        if time.elapsed() < prev {
            time.advance_to(prev);
        }
        let speed = if time.elapsed() < last { 1. } else { 0. };
        time.set_relative_speed(speed);
    }

    pub fn handle_signon(
        mut commands: Commands,
        stage: Res<State<SignOn>>,
        mut conn: ResMut<Connection>,
        registry: Single<&Registry, With<ClientRoot>>,
    ) -> Result<(), ClientError> {
        // `SignOn` starts as `Not`, and this runs the first time a connection exists. We haven't
        // received a sign-on stage from the server yet, so there's nothing to do.
        if stage.0 == SignOnStage::Not {
            return Ok(());
        }

        let client_vars: ClientVars = registry.read_cvars()?;

        if stage.0 == SignOnStage::Done {
            commands.set_state_if_different(ClientGameState::InGame);
        }

        conn.handle_signon(stage.0, &client_vars)?;

        Ok(())
    }

    pub fn lock_cursor(
        mut cursor_options: Single<&mut CursorOptions, (With<Window>, With<PrimaryWindow>)>,
        registry: Single<&Registry, With<ClientRoot>>,
        focus: Res<State<InputFocus>>,
        csqc_cursor: Option<Res<csqc::hooks::CsqcCursor>>,
        csqc: Option<Res<csqc::Csqc>>,
    ) {
        // CSQC can ask for the cursor to be free, e.g. for its own menus.
        let csqc_cursor = csqc.is_some() && csqc_cursor.is_some_and(|cursor| cursor.enabled);
        let (grab_mode, visible) =
            if *focus == InputFocus::Game && registry.is_pressed("mlook") && !csqc_cursor {
                (CursorGrabMode::Locked, false)
            } else {
                (CursorGrabMode::None, true)
            };

        // This runs often, so only mark the options as changed when they are.
        if cursor_options.grab_mode != grab_mode {
            cursor_options.grab_mode = grab_mode;
        }
        if cursor_options.visible != visible {
            cursor_options.visible = visible;
        }
    }

    #[expect(clippy::type_complexity, clippy::too_many_arguments)]
    pub fn send_input_to_server(
        client: Single<
            (&Registry, &CvarCache<MoveVars>, &CvarCache<MouseVars>, &MouseDelta),
            With<ClientRoot>,
        >,
        mut conn: ResMut<Connection>,
        frame_time: Res<Time<Virtual>>,
        mut client_events: MessageWriter<ClientMessage>,
        mut impulses: MessageReader<Impulse>,
        intermission: Res<HudIntermission>,
        mut history: ResMut<InputHistory>,
        csqc_sensitivity: Option<Res<csqc::hooks::CsqcSensitivity>>,
    ) -> Result<(), ClientError> {
        fn handle_input(
            registry: &Registry,
            frame_time: Duration,
            look_angles: &mut QAngles,
            move_vars: MoveVars,
            mouse_vars: MouseVars,
            mouse_delta: Vec2,
            impulse: Option<u8>,
        ) -> Option<ClientCmd> {
            let mlook = registry.is_pressed("mlook");

            let mut move_left = registry.is_pressed("moveleft");
            let mut move_right = registry.is_pressed("moveright");
            if registry.is_pressed("strafe") {
                move_left |= registry.is_pressed("left");
                move_right |= registry.is_pressed("right");
            }

            let mut sidemove =
                move_vars.cl_sidespeed * (move_right as i32 - move_left as i32) as f32;

            let mut upmove = move_vars.cl_upspeed
                * (registry.is_pressed("moveup") as i32 - registry.is_pressed("movedown") as i32)
                    as f32;

            let mut forwardmove = 0.0;
            if !registry.is_pressed("klook") {
                forwardmove +=
                    move_vars.cl_forwardspeed * f32::from(registry.is_pressed("forward"));
                forwardmove -= move_vars.cl_backspeed * f32::from(registry.is_pressed("back"));
            }

            if registry.is_pressed("speed") {
                sidemove *= move_vars.cl_movespeedkey;
                upmove *= move_vars.cl_movespeedkey;
                forwardmove *= move_vars.cl_movespeedkey;
            }

            let mut button_flags = ButtonFlags::empty();

            for (action, flag) in [
                ("attack", ButtonFlags::ATTACK),
                ("jump", ButtonFlags::JUMP),
                ("use", ButtonFlags::USE),
            ] {
                if registry.is_pressed(action) {
                    button_flags |= flag;
                }
            }

            if mlook {
                let pitch_factor = mouse_vars.pitch_factor * mouse_vars.sensitivity;
                let yaw_factor = mouse_vars.yaw_factor * mouse_vars.sensitivity;
                let mouse_move = mouse_delta * Vec2::new(yaw_factor, pitch_factor);
                look_angles.yaw_deg -= mouse_move.x;
                look_angles.pitch_deg += mouse_move.y;

                look_angles.yaw_deg %= 360.;
                look_angles.pitch_deg = look_angles.pitch_deg.clamp(-90., 90.);
            }

            Some(ClientCmd::Move {
                delta_time: frame_time,
                angles: *look_angles,
                fwd_move: forwardmove as i32,
                side_move: sidemove as i32,
                up_move: upmove as i32,
                button_flags,
                // TODO: Is `impulse 0` correct?
                impulse: impulse.map(u32::from).unwrap_or_default(),
            })
        }

        let Connection {
            client_state,
            target: ConnectionTarget::Server { stage: ConnectionStage::Connected, .. },
            ..
        } = &mut *conn
        else {
            return Ok(());
        };

        // TODO: Error handling
        let (registry, move_vars, mouse_vars, &MouseDelta(mouse_delta)) = *client;
        let move_vars = move_vars.read(registry).unwrap();
        let mut mouse_vars = mouse_vars.read(registry).unwrap();
        if let Some(scale) = csqc_sensitivity {
            mouse_vars.sensitivity *= scale.0;
        }

        let impulse = impulses.read().map(|i| i.0).reduce(|a, b| a | b);

        let mut dummy_look_angles = QAngles::default();

        // During intermission the view is fixed to the angles the server set (vanilla ignores
        // `cl.viewangles` in `V_CalcIntermissionRefdef`), so mouse-look must not move it. Moves
        // are still sent, as the buttons are used to leave the intermission.
        let look_angles = match client_state.as_mut() {
            Some(state) if intermission.0.is_none() => &mut state.look_angles,
            _ => &mut dummy_look_angles,
        };

        let Some(move_cmd) = handle_input(
            registry,
            frame_time.delta(),
            look_angles,
            move_vars,
            mouse_vars,
            mouse_delta,
            impulse,
        ) else {
            return Ok(());
        };

        if let ClientCmd::Move {
            delta_time,
            angles,
            fwd_move,
            side_move,
            up_move,
            button_flags,
            impulse,
        } = &move_cmd
        {
            let buttons = [(ButtonFlags::ATTACK, 1), (ButtonFlags::JUMP, 2), (ButtonFlags::USE, 4)]
                .into_iter()
                .filter(|(flag, _)| button_flags.contains(*flag))
                .fold(0, |bits, (_, bit)| bits | bit);
            history.push(InputFrame {
                sequence: 0,
                timelength: delta_time.as_secs_f32(),
                angles: Vec3::new(angles.pitch_deg, angles.yaw_deg, angles.roll_deg),
                movevalues: Vec3::new(*fwd_move as f32, *side_move as f32, *up_move as f32),
                buttons,
                impulse: *impulse,
            });
        }
        client_events.write(ClientMessage {
            client_id: net::LOCAL_CLIENT_ID,
            kind: MessageKind::Unreliable,
            payload: ClientPayload::Structured([move_cmd].into()),
        });

        // TODO: Refresh input (e.g. mouse movement)

        Ok(())
    }

    /// Writes the client's own look angles to the view entity's `Transform`, bypassing
    /// interpolation. This only applies when connected to a server (including listen
    /// servers), as view angles should be interpolated for demos.
    pub fn apply_local_view_angles(conn: Res<Connection>, mut transforms: Query<&mut Transform>) {
        let Connection {
            client_state: Some(state),
            target: ConnectionTarget::Server { stage: ConnectionStage::Connected, .. },
            ..
        } = &*conn
        else {
            return;
        };

        let Some(&view) = state.view.and_then(|id| state.server_entity_to_client_entity.get(&id))
        else {
            return;
        };

        if let Ok(mut transform) = transforms.get_mut(view) {
            let QAngles { pitch_deg, yaw_deg, roll_deg } = state.look_angles;
            let angles: QAngles = [-pitch_deg, yaw_deg, roll_deg].into();

            let rotation = angles.into();
            if transform.rotation != rotation {
                transform.rotation = rotation;
            }
        }
    }

    pub fn process_network_messages(
        state: Res<Connection>,
        mut qsock: ResMut<QSocket>,
        mut server_events: MessageWriter<ServerMessage>,
        mut client_events: MessageReader<ClientMessage>,
    ) -> Result<(), NetError> {
        let (blocking_mode, decoder) = match &state.target {
            // if we're in the game, don't block waiting for messages
            ConnectionTarget::Server { stage: ConnectionStage::Connected, decoder, .. } => {
                (BlockingMode::NonBlocking, decoder)
            }

            // otherwise, give the server some time to respond
            // TODO: might make sense to make this a future or something
            ConnectionTarget::Server { stage: ConnectionStage::SignOn(_), decoder, .. } => {
                (BlockingMode::Timeout(Duration::from_secs(5)), decoder)
            }

            _ => return Ok(()),
        };

        server_events.write(ServerMessage {
            client_id: 0,
            kind: MessageKind::Reliable,
            payload: ServerPayload::Encoded(qsock.recv_msg(blocking_mode)?.into()),
        });

        let protocol = decoder.protocol();
        for event in client_events.read() {
            let packet = match &event.payload {
                ClientPayload::Structured(cmds) => {
                    let mut packet = Vec::new();
                    for cmd in cmds.iter() {
                        if let Err(e) = protocol.encode_client_cmd(cmd, &mut packet) {
                            warn_once!("Dropping client command: {e}");
                        }
                    }
                    packet
                }
                ClientPayload::Encoded(packet) => packet.to_vec(),
            };
            match event.kind {
                MessageKind::Unreliable => qsock.send_msg_unreliable(&packet)?,
                MessageKind::Reliable => qsock.begin_send_msg(&packet)?,
            }
        }

        Ok(())
    }

    pub fn wait_for_load(
        mut commands: Commands,
        mut conn: ResMut<Connection>,
        bsp_assets: Res<Assets<Bsp>>,
        worldspawn: Query<&Worldspawn>,
        asset_server: Res<AssetServer>,
        csqc_load: Option<Res<csqc::CsqcLoad>>,
    ) {
        // Keep showing the loading screen until CSQC has loaded (or failed to).
        if csqc::csqc_loading(csqc_load.as_deref()) {
            return;
        }

        let Some(client_state) = &mut conn.client_state else {
            commands.set_state_if_different(ClientGameState::Disconnected);
            return;
        };

        let Ok(worldspawn) = worldspawn.get(client_state.worldspawn) else {
            commands.set_state_if_different(ClientGameState::Disconnected);
            return;
        };

        if let Some(bsp) = bsp_assets.get(&worldspawn.bsp) {
            // Like `Fog_NewMap` and `Sky_NewMap`, each level starts with its worldspawn's fog and
            // skybox.
            let worldspawn_ent = bsp.entities.worldspawn();
            let worldspawn_fog = worldspawn_ent
                .and_then(|worldspawn| worldspawn.properties.get("fog"))
                .and_then(|fog| fog::Fog::parse(fog))
                .unwrap_or_default();
            let worldspawn_sky = worldspawn_ent.and_then(skybox::MapSkybox::worldspawn_name);
            commands.entity(client_state.worldspawn).insert((
                bsp.transform,
                fog::MapFog::new(worldspawn_fog),
                skybox::MapSkybox::new(worldspawn_sky, &asset_server),
            ));
            client_state.populate_model_precache(bsp);

            commands.set_state_if_different(ClientGameState::WaitForServer);
        }
    }

    pub fn disconnect(
        mut commands: Commands,
        conn: Res<Connection>,
        mut time: ResMut<Time<Virtual>>,
    ) {
        // `follow_server_time` may have stopped the clock, and won't run again to restart it.
        time.set_relative_speed(1.);
        commands.queue(csqc::Shutdown);

        if let Some(state) = &conn.client_state
            && let Ok(mut worldspawn) = commands.get_entity(state.worldspawn)
        {
            worldspawn.try_despawn();
        }

        commands.remove_resource::<Connection>();
        commands.remove_resource::<QSocket>();
        commands.set_state_if_different(ClientGameState::Disconnected);

        // don't allow game focus when disconnected
        commands.set_state_if_different(InputFocus::Console);
    }

    pub fn connect(mut commands: Commands, mut connections: MessageReader<NewConnection>) {
        // If we request multiple connections, we only care about the last one.
        let Some(new_connection) = connections.read().last() else {
            return;
        };

        if new_connection.socket().is_some() {
            todo!("Need to remove connection from the command and put it here");
        }

        // TODO: The server should be able to communicate this to the client, but the
        // default is 20fps
        commands.insert_resource(Time::from_max_delta(Duration::from_millis(1000 / 20)));
        commands.insert_resource(Connection::from(new_connection));
        // A new connection signs on from the start. Sign-on replies are only sent when `SignOn`
        // changes, so if this were left at the previous connection's stage (e.g. `Prespawn`, if
        // the level was changed again before signing on), the same stage from the new server
        // would be ignored and the client would wait forever. This runs before server messages
        // are parsed, so the reset always happens before the new server's first stage.
        commands.set_state(SignOn(SignOnStage::Not));
        commands.set_state_if_different(ClientGameState::WaitForServer);
        commands.set_state_if_different(InputFocus::Game);
    }

    pub mod frame {
        use std::collections::VecDeque;

        use crate::client::server_msg::ServerMsgCtx;

        use super::*;

        #[derive(Component, Reflect)]
        #[reflect(Component)]
        #[relationship(relationship_target = ViewEntities)]
        pub struct ViewFor(pub Entity);

        #[derive(Component, Reflect)]
        #[reflect(Component)]
        #[relationship_target(relationship = ViewFor, linked_spawn)]
        pub struct ViewEntities(Vec<Entity>);

        pub fn parse_server_message(
            mut conn: ResMut<Connection>,
            time: ResMut<Time<Virtual>>,
            mut server_cmds: MessageWriter<ServerCmd>,
            server_events: Res<Messages<ServerMessage>>,
            asset_server: Res<AssetServer>,
            demos: Res<Assets<Demo>>,
            state: Res<State<ClientGameState>>,
        ) -> Result<ConnectionStatus, ClientError> {
            // Collect the server's messages every frame, even while fast-forwarding, because they
            // only live for a short while.
            if let ConnectionTarget::Server { reader, pending, decoder, .. } = &mut conn.target {
                for ServerMessage { client_id, payload, .. } in reader.read(&server_events) {
                    // TODO: Actually use correct client id
                    if *client_id == 0 {
                        payload.decode_into(decoder, pending);
                    }
                }
            }

            // Wait until the demo catches up with the last message. A server's messages are read as
            // they arrive instead, and the client's time follows them (see `follow_server_time`).
            if matches!(conn.target, ConnectionTarget::Demo { .. })
                && *state.get() == ClientGameState::InGame
                && time.elapsed() < conn.last_msg_time
            {
                return Ok(ConnectionStatus::Maintain);
            }

            // TODO: Shuld "wait for demo load" logic be in its own system?
            let server_update = match conn.target.recv(&asset_server, &demos)? {
                Ok(update) => update,
                Err(status) => return Ok(status),
            };

            let ServerUpdate { message, angles, track_override } = server_update;
            let view_id = conn.client_state.as_ref().and_then(|s| s.view);

            server_cmds.write_batch(message.into_iter().map(|cmd| {
                ServerUpdate { message: cmd, angles, track_override }.into_cmd(view_id)
            }));

            Ok(ConnectionStatus::Maintain)
        }

        pub fn execute_server_msg(
            In(status): In<Result<ConnectionStatus, ClientError>>,
            mut pending_messages: Local<VecDeque<ServerCmd>>,
            mut server_cmds: MessageReader<ServerCmd>,
            mut ctx: ServerMsgCtx,
        ) -> Result<ConnectionStatus, ClientError> {
            use ConnectionStatus as S;

            match status? {
                S::Maintain => {}
                s => return Ok(s),
            }

            macro_rules! msg_todo {
                ($cmd_name:expr) => {{ debug!("TODO: {}", $cmd_name) }};
            }

            let mut server_cmds = server_cmds.read().cloned();

            let status = loop {
                let Some(cmd) = pending_messages.pop_front().or_else(|| server_cmds.next()) else {
                    break S::Maintain;
                };

                // Entity updates are applied in batches, which must be applied before any command
                // that comes after them.
                if !matches!(cmd, ServerCmd::FastUpdate(..)) {
                    ctx.flush_entity_updates();
                }

                if !matches!(
                    cmd,
                    ServerCmd::FastUpdate(..) | ServerCmd::Time { .. } | ServerCmd::PlayerData(..)
                ) {
                    debug!("CMD: {cmd:?}");
                } else {
                    trace!("CMD: {cmd:?}");
                }

                // Only updates keep an entity visible, like Quake drawing only entities whose
                // `msgtime` is the latest message's (baselines don't count).
                if let ServerCmd::FastUpdate(update) = &cmd
                    && let Some(state) = &mut ctx.conn.client_state
                {
                    let ent_id = update.ent_id;
                    state.mark_entity_alive(ent_id);
                    if let Some(entity) = state.enable_entity(ent_id) {
                        ctx.commands.entity(entity).queue(state::enable_recursive);
                    }
                }

                match cmd {
                    ServerCmd::ServerInfo {
                        max_clients,
                        game_type,
                        message,
                        model_precache,
                        sound_precache,
                    } => {
                        ctx.server_info(
                            max_clients,
                            game_type,
                            message,
                            model_precache,
                            sound_precache,
                        )?;
                        // Stop here so the new level can load before any further messages.
                        break S::Maintain;
                    }

                    ServerCmd::Disconnect => {
                        return Ok(match &ctx.conn.target {
                            ConnectionTarget::Demo { .. } => S::NextDemo,
                            ConnectionTarget::Server { .. } => S::Disconnect,
                        });
                    }

                    // The decoder switches protocol on `svc_version`, and fails on unknown ones.
                    ServerCmd::Version { .. } => {}

                    ServerCmd::Bad => warn!("Invalid command from server"),
                    ServerCmd::NoOp | ServerCmd::SetPause { .. } => {}

                    ServerCmd::CdTrack { track, .. } => {
                        ctx.commands.write_message(MixerMessage::StartMusic(Some(
                            sound::MusicSource::TrackId(track as usize),
                        )));
                    }
                    ServerCmd::CenterPrint { text } if ctx.csqc.is_some() => {
                        ctx.commands.queue(csqc::hooks::CenterPrint(text));
                    }
                    ServerCmd::CenterPrint { text } => {
                        ctx.console_output.set_center_print(text, &ctx.wall_time);
                    }
                    ServerCmd::Print { text } if ctx.csqc.is_some() => {
                        ctx.commands.queue(csqc::hooks::Print(text));
                    }
                    ServerCmd::Print { text } => {
                        ctx.console_output.print_alert(text.raw, &ctx.wall_time)
                    }
                    ServerCmd::StuffText { text } => ctx.stuff_text(text),

                    ServerCmd::PlayerData(player_data) => {
                        ctx.commands
                            .run_system_cached_with(ClientState::update_player, player_data);
                    }
                    ServerCmd::Damage { armor, blood, source } if ctx.csqc.is_some() => {
                        ctx.commands.queue(csqc::hooks::Damage { armor, blood, source });
                    }
                    ServerCmd::Damage { armor, blood, source } => {
                        ctx.commands
                            .run_system_cached_with(view::handle_damage, (armor, blood, source));
                    }

                    ServerCmd::Cutscene { text } => {
                        ctx.start_intermission(IntermissionKind::Cutscene { text })
                    }
                    ServerCmd::Finale { text } => {
                        ctx.start_intermission(IntermissionKind::Finale { text })
                    }
                    ServerCmd::Intermission => {
                        ctx.start_intermission(IntermissionKind::Intermission)
                    }
                    ServerCmd::FoundSecret => ctx.level_stats.secrets += 1,
                    ServerCmd::KilledMonster => ctx.level_stats.monsters += 1,
                    ServerCmd::UpdateStat { stat, value } => ctx.update_stat(stat, value),

                    ServerCmd::FastUpdate(ent_update) => ctx.fast_update(ent_update),
                    ServerCmd::SpawnBaseline { ent_id, state } => ctx.spawn_baseline(ent_id, state),
                    // TODO: Render FitzQuake's alpha for static entities.
                    ServerCmd::SpawnStatic { state } => ctx.spawn_static(state),
                    ServerCmd::SetAngle { angles } => ctx.set_angle(angles),
                    ServerCmd::SetView { ent_id } => ctx.set_view(ent_id),
                    ServerCmd::SignOnStage { stage } => {
                        ctx.commands.set_state_if_different(SignOn(stage));
                    }
                    ServerCmd::Time { time } => ctx.time(time),

                    ServerCmd::Sound {
                        volume,
                        attenuation,
                        entity_id,
                        channel,
                        sound_id,
                        position,
                    } => ctx.sound(volume, attenuation, entity_id, channel, sound_id, position),
                    ServerCmd::StaticSound { origin, sound_id, volume, attenuation } => {
                        ctx.static_sound(origin, sound_id, volume, attenuation)
                    }
                    ServerCmd::StopSound { entity_id, channel } => {
                        ctx.stop_sound(entity_id, channel)
                    }

                    ServerCmd::LightStyle { id, value } => ctx.lightstyle(id, value)?,
                    ServerCmd::Particle { origin, direction, count, color } => {
                        ctx.particle(origin, direction, count, color)
                    }
                    ServerCmd::TempEntity { temp_entity } => ctx.temp_entity(&temp_entity),
                    ServerCmd::UpdateColors { player_id, new_colors } => {
                        ctx.update_player_info(player_id, |player| player.colors = new_colors)
                    }
                    ServerCmd::UpdateFrags { player_id, new_frags } => {
                        ctx.update_player_info(player_id, |player| player.frags = new_frags)
                    }
                    ServerCmd::UpdateName { player_id, new_name } => {
                        ctx.update_player_info(player_id, |player| player.name = new_name)
                    }
                    ServerCmd::SellScreen => msg_todo!("Display upsell screen"),
                    ServerCmd::BonusFlash => ctx.stuff_text("bf\n".into()),
                    // TODO: Render skyboxes and fog. Needs a design for the renderer.
                    ServerCmd::Skybox { name } => {
                        ctx.commands.write_message(skybox::SetSkybox(Some(name.to_string())));
                    }
                    ServerCmd::Fog { density, color, time } => {
                        ctx.commands.write_message(fog::SetFog {
                            density: Some(density),
                            color: Some(color.into()),
                            time,
                        });
                    }
                }
            };

            ctx.flush_entity_updates();
            pending_messages.extend(server_cmds);

            Ok(status)
        }

        pub fn advance_frame(
            In(status): In<Result<ConnectionStatus, ClientError>>,
            mut conn: ResMut<Connection>,
            mut to_server: MessageWriter<ClientMessage>,
        ) -> Result<ConnectionStatus, ClientError> {
            match status? {
                ConnectionStatus::Maintain => {}
                // if Disconnect or NextDemo, delegate up the chain
                s => return Ok(s),
            }

            if let ConnectionTarget::Server { compose, .. } = &mut conn.target {
                // respond to the server
                if !compose.is_empty() {
                    to_server.write(ClientMessage {
                        client_id: net::LOCAL_CLIENT_ID,
                        kind: MessageKind::Reliable,
                        payload: ClientPayload::Structured(compose.drain(..).collect()),
                    });
                }
            }

            Ok(ConnectionStatus::Maintain)
        }

        pub fn end_frame(
            // TODO: This can almost certainly be simplified.
            In(status): In<Result<ConnectionStatus, ClientError>>,
            mut commands: Commands,
            asset_server: Res<AssetServer>,
            mut demo_queue: ResMut<DemoQueue>,
        ) -> Result<(), ClientError> {
            use ConnectionStatus as S;
            let new_conn = match status? {
                S::Maintain => return Ok(()),
                // if client is already disconnected, this is a no-op
                S::Disconnect => None,

                // get the next demo from the queue
                S::NextDemo => demo_queue
                    .next_demo()
                    .map(|demo| NewConnection::Demo(asset_server.load(format!("{demo}.dem")))),
            };

            if let Some(new_conn) = new_conn {
                commands.write_message(new_conn);
            } else {
                commands.write_message(Disconnect);
            }

            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::{ecs::entity_disabling::Disabled, state::app::StatesPlugin};
    use seismon_bsp::bsp::Bsp;

    use super::*;
    use crate::common::net::EntityState;

    #[test]
    fn new_connections_restart_sign_on() {
        let mut app = App::new();
        app.add_plugins(StatesPlugin)
            .init_state::<SignOn>()
            .init_state::<ClientGameState>()
            .init_state::<InputFocus>()
            .add_message::<NewConnection>()
            .add_systems(PreUpdate, systems::connect);

        // The previous level was changed before the client finished signing on.
        app.world_mut().resource_mut::<NextState<SignOn>>().set(SignOn(SignOnStage::Prespawn));
        app.update();
        assert_eq!(app.world().resource::<State<SignOn>>().0, SignOnStage::Prespawn);

        app.world_mut().write_message(NewConnection::Server(
            None,
            ConnectionStage::SignOn(SignOnStage::Prespawn),
        ));
        app.update();
        assert_eq!(app.world().resource::<State<SignOn>>().0, SignOnStage::Not);
    }

    /// The server ID of the entity in [`EntityApp`].
    const ENT: u32 = 5;
    /// The precached model it uses.
    const MODEL: u32 = 2;

    /// A client connected to a fake server, which is sent server messages directly.
    struct EntityApp(App);

    impl EntityApp {
        fn new() -> Self {
            let mut app = App::new();
            app.add_plugins((
                MinimalPlugins,
                AssetPlugin::default(),
                StatesPlugin,
                TransformPlugin,
                bevy::camera::visibility::VisibilityPlugin,
            ))
            .init_asset::<WorldAsset>()
            .init_asset::<Bsp>()
            .init_asset::<Mesh>()
            .init_asset::<bevy::mesh::skinning::SkinnedMeshInverseBindposes>()
            .init_asset::<bevy_seedling::prelude::AudioSample>()
            .init_state::<SignOn>()
            .init_resource::<ConsoleOutput>()
            .init_resource::<LevelStats>()
            .init_resource::<HudIntermission>()
            .add_message::<ServerCmd>()
            .add_systems(
                Update,
                (|| Ok(ConnectionStatus::Maintain)).pipe(systems::frame::execute_server_msg).map(
                    |status| {
                        status.unwrap();
                    },
                ),
            );

            let world = app.world_mut();
            let template = world.spawn_empty().id();
            world.insert_resource(SeismonGameSettings {
                base_dir: default(),
                game: None,
                camera_templates: default(),
                default_world_camera_template: template,
                default_overlay_camera_template: template,
            });
            world.spawn(ClientRoot);

            let asset_server = world.resource::<AssetServer>().clone();
            let mut commands = world.commands();
            let state = ClientState::from_server_info(
                &mut commands.spawn_empty(),
                &asset_server,
                vec!["maps/test.bsp".into(), "progs/test.mdl".into()],
                vec![],
            )
            .unwrap();
            world.flush();

            let mut conn =
                Connection::from(&NewConnection::Server(None, ConnectionStage::Connected));
            conn.client_state = Some(state);
            conn.connected = true;
            world.insert_resource(conn);

            Self(app)
        }

        /// Sends one server message.
        fn send(&mut self, cmds: impl IntoIterator<Item = ServerCmd>) {
            self.send_many([cmds]);
        }

        /// Sends several server messages which the client receives in the same frame.
        fn send_many(
            &mut self,
            msgs: impl IntoIterator<Item = impl IntoIterator<Item = ServerCmd>>,
        ) {
            for cmds in msgs {
                self.0.world_mut().write_message_batch(cmds);
            }
            self.0.update();
        }

        /// Sends a frame at `time` with updates for `updates`.
        fn frame(&mut self, time: f32, updates: impl IntoIterator<Item = EntityUpdate>) {
            self.send(
                iter::once(ServerCmd::Time { time })
                    .chain(updates.into_iter().map(ServerCmd::FastUpdate)),
            );
        }

        fn entity(&self) -> EntityRef<'_> {
            let conn = self.0.world().resource::<Connection>();
            let entity = conn.client_state.as_ref().unwrap().server_entity_to_client_entity[&ENT];
            self.0.world().entity(entity)
        }

        fn assert_hidden(&self) {
            assert!(self.entity().contains::<Disabled>(), "Entity should be hidden");
        }

        /// Asserts that Bevy will actually draw the entity (and its model).
        fn assert_drawn(&mut self) {
            // Visibility is propagated after the messages are handled.
            self.0.update();
            assert!(
                self.entity().get::<InheritedVisibility>().is_some_and(|vis| vis.get()),
                "Entity is enabled, but Bevy considers it hidden"
            );
        }

        /// Asserts that the entity is shown at `origin`, and whether it is interpolated there.
        fn assert_shown_at(&self, origin: Vec3, interpolated: bool) {
            let entity = self.entity();
            assert!(!entity.contains::<Disabled>(), "Entity should be shown");
            assert!(entity.contains::<WorldAssetRoot>(), "Entity should have a model");
            assert_eq!(
                entity.get::<interpolation::Next<Transform>>().unwrap().component,
                state::entity_state_transform(&EntityState { origin, ..baseline() }),
            );
            assert_eq!(
                !entity.contains::<interpolation::NoInterpolation>(),
                interpolated,
                "Interpolation at {origin}"
            );
        }
    }

    fn baseline() -> EntityState {
        EntityState { model_id: MODEL, ..EntityState::uninitialized() }
    }

    fn update(origin: Vec3) -> EntityUpdate {
        EntityUpdate {
            origin_x: Some(origin.x),
            origin_y: Some(origin.y),
            origin_z: Some(origin.z),
            ..EntityUpdate::empty(ENT)
        }
    }

    /// Servers (including Seismon's) stop sending entities which the client can't see, and start
    /// again when it might. Like Quake, the client must hide them in between, and show them where
    /// they are now when they're sent again, rather than sliding from where they disappeared.
    /// If an entity is disabled in the same frame it's spawned, Bevy never propagates its
    /// visibility, so it must be recalculated when the entity is enabled again.
    #[test]
    fn entities_hidden_as_soon_as_they_spawn_are_drawn_when_sent() {
        let mut app = EntityApp::new();

        // A baseline, then a frame without the entity, both received at once (e.g. while
        // loading).
        app.send_many([
            vec![ServerCmd::Time { time: 1.0 }, baseline().spawn_baseline(ENT)],
            vec![ServerCmd::Time { time: 1.1 }],
        ]);
        app.assert_hidden();

        let a = Vec3::new(10., 0., 0.);
        app.frame(1.2, [update(a)]);
        app.assert_shown_at(a, false);
        app.assert_drawn();
    }

    #[test]
    fn entities_the_server_stops_sending_are_hidden_until_sent_again() {
        let mut app = EntityApp::new();

        // A baseline alone doesn't make an entity visible.
        app.send([ServerCmd::Time { time: 1.0 }, baseline().spawn_baseline(ENT)]);
        assert!(!app.entity().contains::<WorldAssetRoot>(), "Baseline shouldn't be drawn");
        app.frame(1.1, []);
        app.assert_hidden();

        // First seen, which shouldn't be interpolated from the baseline.
        let a = Vec3::new(10., 0., 0.);
        app.frame(1.2, [update(a)]);
        app.assert_shown_at(a, false);

        let b = Vec3::new(20., 0., 0.);
        app.frame(1.3, [update(b)]);
        app.assert_shown_at(b, true);

        // Out of sight. It's hidden when a frame arrives after the one it was missing from.
        app.frame(1.4, []);
        app.frame(1.5, []);
        app.assert_hidden();
        app.frame(1.6, []);
        app.assert_hidden();

        // Back in sight somewhere else, close enough that it wouldn't count as a teleport.
        let c = Vec3::new(50., 0., 0.);
        app.frame(1.7, [update(c)]);
        app.assert_shown_at(c, false);

        // And then moves normally again.
        let d = Vec3::new(60., 0., 0.);
        app.frame(1.8, [update(d)]);
        app.assert_shown_at(d, true);

        // Missing from just one frame still counts as reappearing, like Quake's
        // `msgtime != mtime[1]`.
        app.frame(1.9, []);
        let e = Vec3::new(70., 0., 0.);
        app.frame(2.0, [update(e)]);
        app.assert_shown_at(e, false);
    }
}

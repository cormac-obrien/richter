mod ai;
pub mod app;
pub mod clock;
mod commands;
mod cvars;
pub mod error;
mod host;
pub mod math;
#[doc(hidden)]
pub mod parity;
mod physics;
pub mod precache;
pub mod qc;
mod rng;
pub mod save;
mod spawn;
pub mod world;

pub use self::host::LocalClientRequest;

use std::time::Duration;

use bevy_mod_commands::{
    CName, Cmd, CmdName, CommandOutput, ConsoleError, CvarCache, CvarCacheExt as _, CvarValue,
    OutputType, PendingCommands, Registry, RunCmd, UnhandledCmd, registry_entity,
};
use bevy_mod_scripting::asset::ScriptAsset;
use bevy_mod_scripting_qcvm::{QcOwnedBy, QcString};

use crate::{
    common::{
        console::{ConsolePrint, SeismonConsoleCorePlugin, register_core_commands},
        net::{
            ClientCmd, ClientMessage, ClientPayload, EntityState, FITZQUAKE, MessageKind,
            NetProtocol, NetProtocols, NqProtocolPlugin, ServerCmd, ServerMessage,
            ServerMessageBuf, ServerPayload,
        },
        script::ScriptFn,
    },
    server::{
        error::ServerError,
        math::{AngleVectors, angle_vectors},
        qc::{
            edict::{Edict, EdictTable},
            fields::{
                EntAi, EntCallbacks, EntInfo, EntPhysics, EntPlayer, EntRender, QcTables,
                qc_entity_bundle,
            },
            globals::QcGlobals,
        },
        world::{
            LevelCollision, LevelVis,
            hull::BspLeafContents,
            phys::{CollideKind, Trace},
        },
    },
};

use self::{precache::Precache, rng::ServerRng};

use anyhow::bail;
use arrayvec::ArrayVec;
use bevy::prelude::*;
use seismon_bsp::bsp::Bsp;

use crate::common::shared_asset::{Shared, SharedAssetPlugin};
use hashbrown::HashMap;
use seismon_utils::{QAngles, QString, duration_to_f32};
use serde::{Deserialize, de::DeserializeOwned};
use snafu::{Backtrace, Report};

use crate::common::net::{ClientStat, SignOnStage};

/// The destination of a message in the `Write*` family of QuakeC fns
#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum MsgDest {
    /// Unreliable messages sent to all clients
    #[default]
    Broadcast = 0,
    /// Reliable messages sent to a specific clients (specified by `msg_entity`).
    One = 1,
    /// Reliable messages sent to all clients.
    All = 2,
    /// Write to init string - this is sent on sign-on to all clients.
    Init = 3,
}

impl TryFrom<usize> for MsgDest {
    type Error = ServerError;

    fn try_from(value: usize) -> std::result::Result<Self, Self::Error> {
        const MSG_BROADCAST: usize = MsgDest::Broadcast as usize;
        const MSG_ONE: usize = MsgDest::One as usize;
        const MSG_ALL: usize = MsgDest::All as usize;
        const MSG_INIT: usize = MsgDest::Init as usize;

        match value {
            MSG_BROADCAST => Ok(MsgDest::Broadcast),
            MSG_ONE => Ok(MsgDest::One),
            MSG_ALL => Ok(MsgDest::All),
            MSG_INIT => Ok(MsgDest::Init),
            _ => Err(ServerError::with_msg(format!("Invalid message dest: {value}"))),
        }
    }
}

/// The default tick length for the server, in seconds. The actual tick length is
/// [`clock::ServerClock::tick`], set by `sv_mintic`.
#[cfg(test)]
const TICK_RATE: f32 = 0.05;

/// The number of client slots.
///
/// > TODO: Make this a cvar
const MAX_CLIENTS: usize = 8;

#[derive(Default, Copy, Clone)]
pub struct SeismonServerPlugin;

/// Marks a server entity, which holds the server's [`Registry`] and its local console's
/// [`PendingCommands`]. The server's worldspawn and its clients are children of it.
///
/// Spawn one with [`spawn_server`].
#[derive(Component, Debug, Default)]
pub struct Server;

/// Filters QuakeC engine extensions to the server: the server's VM and its console (see
/// [`SeismonExtensionPlugin::filter`](crate::common::qc::extension::SeismonExtensionPlugin::filter)).
pub type ServerSide = With<Server>;

/// Notifications from a server to whoever is hosting it (e.g. the local client of a listen server).
#[derive(Message, Debug, Clone)]
pub enum ServerEvent {
    /// The server has started loading a level.
    LevelStarted { server: Entity },
    /// The server failed to load or start a level.
    LevelFailed { server: Entity },
    /// Output for the server's local console, e.g. from QuakeC `print` or from commands run by the
    /// host.
    ConsoleOutput { server: Entity, text: QString, ty: OutputType },
    /// Whether the server is running or loading a level. Sent when it changes, and once when the
    /// server starts.
    Status { server: Entity, active: bool },
    /// The server has run all of the [`HostRequest::RunCmd`]s that `host` has sent, of which there
    /// were `count`.
    ///
    /// `host` is whatever the host passed in its requests, and only means something to the host.
    Handled { server: Entity, host: Entity, count: u64 },
    /// The names of the server's commands, cvars and aliases, in reply to
    /// [`HostRequest::ListCommands`].
    CommandList { server: Entity, names: Vec<CName> },
    /// The server set one of its host's cvars (see [`LocalClientReplicatedCvars`](crate::common::console::LocalClientReplicatedCvars)).
    SetLocalClientCvar { server: Entity, name: CName, value: CvarValue },
    /// The current values of the server's cvars, after a
    /// [`LocalClientRequest::SubscribeServerCvars`]: all of them at first, and then the ones that
    /// have changed (see [`LocalServerReplicatedCvars`](crate::common::console::LocalServerReplicatedCvars)).
    ReplicateLocalServerCvars { server: Entity, cvars: Vec<(CName, CvarValue)> },
}

/// Spawns a server entity, with the server's commands and cvars registered on its [`Registry`].
///
/// The caller owns the returned entity: there is no global "current server".
pub fn spawn_server(world: &mut World) -> EntityWorldMut<'_> {
    let mut server = world.spawn((Server, PendingCommands::new(), Name::new("Server")));
    register_core_commands(&mut server);
    commands::register_commands(&mut server);
    cvars::register_cvars(&mut server);
    save::register_commands(&mut server);
    server
}

impl Plugin for SeismonServerPlugin {
    fn build(&self, app: &mut App) {
        // The command machinery is shared with the client if both are running in the same app.
        // The registries are not: each lives on its owner's entity.
        if !app.is_plugin_added::<SeismonConsoleCorePlugin>() {
            app.add_plugins(SeismonConsoleCorePlugin::new());
        }

        // The server loads maps as `Shared<Bsp>`, so that a client in another world doesn't have
        // to load them again. If nothing has set that up (e.g. a sub-app builder with its own
        // `AssetServer`), this world owns its maps.
        if !app.world().contains_resource::<Assets<Shared<Bsp>>>() {
            assert!(
                app.world().contains_resource::<Assets<Bsp>>(),
                "`TrenchBroomPlugins` should be added before `SeismonServerPlugin`, or \
                 `Shared<Bsp>` loading set up with `add_shared_loader`",
            );
            app.add_plugins(SharedAssetPlugin::<Bsp>::default());
        }

        app.add_plugins(NqProtocolPlugin);

        qc::build(app);

        clock::build(app);

        app.cache_cvars::<Server, ServerVars>()
            .cache_cvars::<Server, PlayerVars>()
            .cache_cvars::<Server, PauseVars>()
            .cache_cvars::<Server, VisVars>()
            .cache_cvars::<Server, NetVars>();

        app.init_resource::<ClientMessageQueue>()
            .add_systems(
                // Just before the server ticks, to include messages written earlier this frame.
                RunFixedMainLoop,
                systems::queue_client_messages.in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop),
            )
            .add_systems(clock::ServerPreTick, systems::recv_client_messages)
            .add_systems(
                Update,
                systems::advance_pending_level.run_if(resource_exists::<PendingLevel>),
            )
            .add_systems(
                clock::ServerTick,
                (systems::install_brush_models, systems::server_spawn, systems::server_update)
                    .chain()
                    .run_if(resource_exists::<Session>),
            )
            .add_systems(PostUpdate, systems::server_talkback)
            .add_message::<ClientMessage>()
            .add_message::<ServerMessage>()
            .add_message::<ServerEvent>();

        host::build(app);
        save::build(app);
    }
}

/// [`ClientMessage`]s received since the last tick, as `(client_id, packet)`.
#[derive(Resource, Default)]
pub struct ClientMessageQueue(Vec<(usize, ClientPayload)>);

impl ClientMessageQueue {
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

const NUM_SPAWN_PARAMS: usize = 16;

/// A client connected to a server, in a [`ClientSlots`] slot.
///
/// This lives on its own entity, which is a child of the [`Server`] entity and has its own
/// [`PendingCommands`], so that commands sent by the client are run with the client as their
/// caller. It persists across level changes, unlike the player entity it controls.
#[derive(Component, Debug)]
pub struct Client {
    slot: usize,
    name: QString,
    // TODO: Implement `color`.
    color: u8,
    state: ClientSlotState,
    spawn_params: [f32; NUM_SPAWN_PARAMS],
}

impl Client {
    fn new(slot: usize) -> Self {
        Self {
            slot,
            name: "player".into(),
            color: 0,
            state: ClientSlotState::Connecting,
            spawn_params: [0.; NUM_SPAWN_PARAMS],
        }
    }
}

impl Client {
    /// The slot this client occupies.
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// The player entity controlled by this client, if it is active.
    pub fn entity(&self) -> Option<Entity> {
        match &self.state {
            ClientSlotState::Active(active) => Some(active.entity),
            _ => None,
        }
    }
}

#[derive(Debug)]
/// The state of a client's connection to the server.
pub enum ClientSlotState {
    /// The client is still connecting.
    Connecting,

    /// The client is active.
    Active(ClientActive),
}

type BitSet = hi_sparse_bitset::BitSet<hi_sparse_bitset::config::_256bit>;

#[derive(Debug)]
pub struct ClientActive {
    /// If true, client may execute any command.
    ///
    /// > TODO: Implement client commands properly.
    _privileged: bool,

    /// The entity controlled by this client.
    entity: Entity,

    /// The set of entities for which we've sent a baseline. Boxed so we don't blow up
    /// the size of `ClientSlotState` (level 0 is stored inline).
    sent_baseline: Box<BitSet>,

    /// The most-recent movement command received from this client (see [`LevelState::client_think`]).
    cmd: MoveCmd,
}

/// The movement part of a client's most recent move command
///
/// Equivalent to `usercmd_t`.
#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub struct MoveCmd {
    pub forward: f32,
    pub side: f32,
    pub up: f32,
}

/// A fixed-size pool of client connections. Each occupied slot is an entity with a [`Client`].
pub struct ClientSlots {
    /// Occupied slots are `Some`.
    slots: Vec<Option<Entity>>,
}

impl ClientSlots {
    /// Creates a new pool which supports at most `limit` clients.
    pub fn new(limit: usize) -> ClientSlots {
        let mut slots = Vec::with_capacity(limit);
        slots.resize_with(limit, || None);

        ClientSlots { slots }
    }

    /// The occupied slots, and the entity of the client in each.
    pub fn connected_clients(&self) -> impl Iterator<Item = (usize, Entity)> + '_ {
        self.slots.iter().enumerate().filter_map(|(i, v)| Some((i, (*v)?)))
    }

    /// The entity of the client in a slot, or `None` if the slot is unoccupied or out of range.
    pub fn get(&self, slot: usize) -> Option<Entity> {
        *self.slots.get(slot)?
    }

    /// Returns the maximum number of simultaneous clients.
    pub fn limit(&self) -> usize {
        self.slots.len()
    }

    /// Spawns a new client entity in `slot`, as a child of `server`, returning it. Returns `None`
    /// if `slot` is out of range. Any client already in the slot is despawned.
    pub fn occupy(&mut self, world: &mut World, server: Entity, slot: usize) -> Option<Entity> {
        let entry = self.slots.get_mut(slot)?;
        if let Some(old) = entry.take() {
            world.despawn(old);
        }

        let client = world
            .spawn((
                Client::new(slot),
                PendingCommands::new(),
                ChildOf(server),
                Name::new(format!("Client {slot}")),
            ))
            .id();
        *entry = Some(client);
        Some(client)
    }

    /// Despawns every client.
    pub fn despawn_all(&mut self, world: &mut World) {
        for client in self.slots.iter_mut().filter_map(Option::take) {
            if let Ok(entity) = world.get_entity_mut(client) {
                entity.despawn();
            }
        }
    }
}

/// Server state that persists between levels.
pub struct SessionPersistent {
    client_slots: ClientSlots,
    /// The `serverflags` global, saved between levels (e.g. the episode runes).
    ///
    /// This is a float rather than a bitflags type, as QuakeC can store arbitrary values in it.
    serverflags: f32,
}

impl SessionPersistent {
    pub fn new(max_clients: usize) -> SessionPersistent {
        SessionPersistent { client_slots: ClientSlots::new(max_clients), serverflags: 0. }
    }
}

/// The state of a server.
pub enum SessionState {
    /// The server is loading.
    ///
    /// Certain operations, such as precaching, are only permitted while the
    /// server is loading a level.
    Loading,

    /// The server is active (in-game).
    Active,
}

/// A level which is waiting for its assets to load before it can be spawned.
///
/// See `systems::advance_pending_level`.
#[derive(Resource)]
pub struct PendingLevel {
    /// The [`Server`] entity loading this level.
    server: Entity,
    /// The path of the map, e.g. `maps/e1m1.bsp`.
    map_name: String,
    bsp: Handle<Shared<Bsp>>,
    progs: Handle<ScriptAsset>,
    /// The worldspawn entity, once the VM has been attached to it.
    worldspawn: Option<Entity>,
    /// The state carried over from the previous level (for `changelevel` and `restart`), or `None`
    /// to start a fresh session (for `map`).
    persist: Option<SessionPersistent>,
    /// The save to restore instead of spawning the map's entities (for `load`).
    restore: Option<save::SaveGame>,
}

/// A server instance.
#[derive(Resource)]
pub struct Session {
    /// The [`Server`] entity running this session.
    server: Entity,
    persist: SessionPersistent,
    state: SessionState,
    /// Whether the level was restored from a save, and the client hasn't signed on yet. The
    /// client's entity is already in the save, so it isn't spawned again.
    restored: bool,
}

impl Session {
    /// Returns the maximum number of clients allowed on the server.
    pub fn max_clients(&self) -> usize {
        self.persist.client_slots.limit()
    }

    /// The [`Server`] entity running this session.
    pub fn server(&self) -> Entity {
        self.server
    }

    pub fn loading(&self) -> bool {
        matches!(&self.state, SessionState::Loading)
    }
}

/// The slots, client entities and [`ClientActive`] state of the active clients of the current
/// session, in slot order.
fn active_clients(world: &World) -> impl Iterator<Item = (usize, Entity, &ClientActive)> + '_ {
    world.get_resource::<Session>().into_iter().flat_map(move |session| {
        session.persist.client_slots.connected_clients().filter_map(move |(slot, client)| {
            match &world.get::<Client>(client)?.state {
                ClientSlotState::Active(active) => Some((slot, client, active)),
                ClientSlotState::Connecting => None,
            }
        })
    })
}

/// Whether the server's host asked for it to be paused (see [`HostRequest::SetHostPaused`]) and its
/// client is the only one, like Quake pausing single-player games while the console or menu is up.
/// A client in any other slot, even one that is still connecting, keeps the game running.
fn host_paused(pause: Option<&host::LocalPause>, slots: &ClientSlots) -> bool {
    let Some(pause) = pause else {
        return false;
    };

    let mut clients = slots.connected_clients();
    matches!((clients.next(), clients.next()), (Some((slot, _)), None) if slot == pause.client_id)
}

/// The player entities of the active clients, in slot order.
fn active_client_entities(world: &World) -> Vec<Entity> {
    active_clients(world).map(|(_, _, active)| active.entity).collect()
}

/// Ends the current session (if any), despawning its clients. Levels that are still loading are
/// cancelled too.
pub fn end_session(world: &mut World) {
    if let Some(mut session) = world.remove_resource::<Session>() {
        session.persist.client_slots.despawn_all(world);
    }
    if let Some(mut pending) = world.remove_resource::<PendingLevel>()
        && let Some(persist) = &mut pending.persist
    {
        persist.client_slots.despawn_all(world);
    }
}

/// Used for `entity_gravity`. See https://github.com/id-Software/Quake/blob/master/QW/server/sv_phys.c#L946
fn default_entity_gravity() -> f32 {
    1.
}

pub fn limit_vec3(vel: Vec3, max: Option<f32>) -> Vec3 {
    vel.to_array()
        .map(|v| {
            if v.is_finite() {
                if let Some(max) = max { v.clamp(-max, max) } else { v }
            } else {
                error!("Found invalid");
                0.
            }
        })
        .into()
}

/// The magical bhop-enabling acceleration function.
///
/// Quake splits this into aerial/grounded variants but the only difference is
/// limiting the maximum desired speed.
///
/// Equivalent to `SV_Accelerate`/`SV_AirAccelerate`
pub fn accelerate(vel: Vec3, wish_dir: Vec3, wish_speed: f32, accel_speed: f32) -> Vec3 {
    let current_speed = vel.dot(wish_dir);
    let add_speed = wish_speed - current_speed;
    if add_speed <= 0. {
        return vel;
    }

    vel + accel_speed.min(add_speed) * wish_dir
}

/// Slows a player who is running into a wall, depending on how directly they are facing it.
///
/// `forward` is the player's view direction and `wall_normal` faces out of the wall. The
/// component of the velocity into the wall is removed, and the rest of the horizontal velocity is
/// scaled down the more directly the player faces the wall. Vertical velocity is unchanged.
///
/// Equivalent to `SV_WallFriction`.
pub fn wall_friction(velocity: Vec3, forward: Vec3, wall_normal: Vec3) -> Vec3 {
    let d = wall_normal.dot(forward) + 0.5;
    if d >= 0. {
        return velocity;
    }

    let side = velocity - wall_normal * wall_normal.dot(velocity);
    (side.xy() * (1. + d)).extend(velocity.z)
}

/// Calculates a swimming player's new velocity.
///
/// Swimming follows the full view direction (`view`, from `v_angle`), and `cmd.up` moves straight
/// up or down. With no input at all the player slowly sinks.
///
/// Equivalent to `SV_WaterMove`.
pub fn water_move(
    velocity: Vec3,
    view: &AngleVectors,
    cmd: &MoveCmd,
    max_speed: f32,
    friction: f32,
    accel: f32,
    dt: f32,
) -> Vec3 {
    /// How fast a player with no input tries to sink.
    const DRIFT_SPEED: f32 = 60.;
    /// Swimming is slower than walking by this factor.
    const SWIM_SPEED_SCALE: f32 = 0.7;

    let mut wish_vel = view.forward * cmd.forward + view.right * cmd.side;
    if cmd.forward == 0. && cmd.side == 0. && cmd.up == 0. {
        wish_vel.z -= DRIFT_SPEED;
    } else {
        wish_vel.z += cmd.up;
    }

    let mut wish_speed = wish_vel.length();
    if wish_speed > max_speed {
        wish_vel *= max_speed / wish_speed;
        wish_speed = max_speed;
    }
    wish_speed *= SWIM_SPEED_SCALE;

    // Water friction, which unlike ground friction is in 3D and has no stop speed.
    let speed = velocity.length();
    let (mut velocity, new_speed) = if speed != 0. {
        let new_speed = (speed - dt * speed * friction).max(0.);
        (velocity * (new_speed / speed), new_speed)
    } else {
        (velocity, 0.)
    };

    // Water acceleration. Unlike `accelerate`, this compares against the whole speed rather than
    // the speed in the wished-for direction.
    if wish_speed == 0. {
        return velocity;
    }

    let add_speed = wish_speed - new_speed;
    if add_speed <= 0. {
        return velocity;
    }

    let accel_speed = (accel * wish_speed * dt).min(add_speed);
    velocity += accel_speed * wish_vel.normalize_or_zero();

    velocity
}

/// Calculates how far to roll the player model during a strafe.
///
/// Equivalent to `V_CalcRoll`
pub(crate) fn calc_roll(angles: Vec3, velocity: Vec3) -> f32 {
    /// Equivalent to `cl_rollangle`
    // TODO: Make this a cvar
    const ROLL_ANGLE: f32 = 2.;
    /// Equivalent to `cl_rollspeed`
    // TODO: Make this a cvar
    const ROLL_SPEED: f32 = 200.;

    let side = velocity.dot(angle_vectors(angles).right);
    let sign = if side < 0. { -1. } else { 1. };
    let side = side.abs();
    let side = if side < ROLL_SPEED { side * ROLL_ANGLE / ROLL_SPEED } else { ROLL_ANGLE };

    side * sign
}

/// Nulls out the component of `velocity` pointing into a surface, scaled by
/// `overbounce`.
///
/// Equivalent to `ClipVelocity`
pub(crate) fn clip_velocity(velocity: Vec3, normal: Vec3, overbounce: f32) -> Vec3 {
    const STOP_EPSILON: f32 = 0.1;

    let backoff = velocity.dot(normal) * overbounce;
    (velocity - normal * backoff)
        .to_array()
        .map(|v| if v.abs() < STOP_EPSILON { 0. } else { v })
        .into()
}

/// Converts leaf contents to the values QuakeC expects.
pub(crate) const fn quake_contents(contents: BspLeafContents) -> f32 {
    -(contents as i32 as f32)
}

/// Returns whether `contents` counts as being in liquid.
///
/// **NOTE**: Sky is counted as a liquid, a quirk inherited from Quake.
pub(crate) fn is_liquid(contents: BspLeafContents) -> bool {
    contents as i32 >= BspLeafContents::Water as i32
}

#[derive(Copy, Clone, PartialEq, Deserialize)]
pub struct ServerVars {
    #[serde(rename(deserialize = "sv_gravity"))]
    pub gravity: f32,
    #[serde(skip, default = "default_entity_gravity")]
    pub entity_gravity: f32,
    #[serde(rename(deserialize = "sv_maxvelocity"))]
    pub max_entity_velocity: f32,
    #[serde(rename(deserialize = "sv_stepheight"))]
    pub max_step: f32,
}

#[derive(Copy, Clone, PartialEq, Deserialize)]
pub struct PlayerVars {
    #[serde(rename(deserialize = "sv_maxspeed"))]
    pub max_speed: f32,
    #[serde(rename(deserialize = "sv_maxairspeed"))]
    pub max_air_speed: f32,
    #[serde(rename(deserialize = "sv_stopspeed"))]
    pub stop_speed: f32,
    #[serde(rename(deserialize = "sv_accelerate"))]
    pub accel: f32,
    #[serde(rename(deserialize = "sv_friction"))]
    pub ground_friction: f32,
    /// Multiplier for `ground_friction` when the player is about to walk off an edge.
    #[serde(rename(deserialize = "edgefriction"))]
    pub edge_friction: f32,
}

/// Whether the server is paused.
#[derive(Copy, Clone, Deserialize)]
struct PauseVars {
    #[serde(rename(deserialize = "sv_paused"))]
    paused: u8,
}

/// Cvars controlling which entities are sent to clients.
#[derive(Copy, Clone, Deserialize)]
struct VisVars {
    /// If nonzero, send every entity to every client instead of only those in their PVS.
    #[serde(rename(deserialize = "sv_novis"))]
    no_vis: u8,
    /// If nonzero, only send attenuated sounds to clients in their potentially hearable set.
    #[serde(rename(deserialize = "sv_phs"))]
    phs: u8,
}

/// A sound waiting to be sent with the next snapshot.
#[derive(Debug)]
struct BufferedSound {
    cmd: ServerCmd,
    /// Whether to only send this to clients that might hear it, like QuakeWorld's
    /// `MULTICAST_PHS`.
    cull: bool,
    /// The BSP's potentially audible set for the leaf the sound starts in, if it's culled.
    audible: bitvec::vec::BitVec,
}

/// Cvars controlling the network protocol.
#[derive(Copy, Clone, Deserialize)]
struct NetVars {
    /// If nonzero, messages to clients in the same process aren't encoded.
    #[serde(rename(deserialize = "sv_skipprotocol"))]
    skip_protocol: u8,
}

/// The protocol used when no level is running, or `sv_protocol` is invalid.
pub const DEFAULT_PROTOCOL: &dyn NetProtocol = &FITZQUAKE;

/// The protocol of the current level, or [`DEFAULT_PROTOCOL`] if there is none.
fn current_protocol(world: &World) -> &'static dyn NetProtocol {
    world.get_resource::<LevelState>().map_or(DEFAULT_PROTOCOL, |level| level.protocol)
}

/// Whether `server` skips encoding messages for clients in the same process (`sv_skipprotocol`).
///
/// Every client is in the same process for now, as there's no way for remote clients to connect.
fn skip_protocol(world: &World, server: Entity) -> bool {
    cached_cvars::<NetVars>(world, server).is_ok_and(|vars| vars.skip_protocol != 0)
}

/// The payload of a message from `server` to a client.
fn server_payload(world: &World, server: Entity, buf: ServerMessageBuf) -> ServerPayload {
    ServerPayload::new(current_protocol(world), buf, skip_protocol(world, server))
}

/// The protocol for a new level on `server`, chosen by `sv_protocol`.
fn level_protocol(world: &World, server: Entity) -> &'static dyn NetProtocol {
    let id = server_registry(world, server).read_cvar::<String>("sv_protocol").unwrap_or_default();
    let protocol = world.get_resource::<NetProtocols>().and_then(|protocols| protocols.get(&id));

    protocol.unwrap_or_else(|| {
        let known = world
            .get_resource::<NetProtocols>()
            .map(|protocols| protocols.iter().map(|p| p.id()).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        error!(
            "Unknown protocol \"{id}\" (known protocols: {known}), using {}",
            DEFAULT_PROTOCOL.id()
        );
        DEFAULT_PROTOCOL
    })
}

/// Reads `T` from the cvars of `server`, from its [`CvarCache`] if it has one.
fn cached_cvars<T>(world: &World, server: Entity) -> Result<T, ConsoleError>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    let registry = server_registry(world, server);
    match world.get::<CvarCache<T>>(server) {
        Some(cache) => cache.read(registry),
        None => registry.read_cvars(),
    }
}

/// Returns the factor to scale a player's velocity by after applying `friction` for `dt` seconds
/// at horizontal speed `speed`, as in Quake's `SV_UserFriction`.
///
/// Below `stop_speed`, friction acts as if the player were moving at `stop_speed`, so that slow
/// players come to a stop quickly.
pub(crate) fn friction_scale(speed: f32, friction: f32, stop_speed: f32, dt: f32) -> f32 {
    if speed <= 0. {
        return 1.;
    }

    let control = speed.max(stop_speed);
    (speed - dt * control * friction).max(0.) / speed
}

/// Formats a float in the format expected by QuakeC.
///
/// Whole numbers are printed as integers, anything else with one decimal place.
///
/// Equivalent to `PF_ftos`.
pub(crate) fn ftos(f: f32) -> String {
    // TODO: Check the formatting docs to see if there's a single format invocation
    // that does this.
    if f == (f as i32) as f32 { format!("{}", f as i32) } else { format!("{f:5.1}") }
}

/// Formats a vector in the format expected by QuakeC.
///
/// Equivalent to `PF_vtos`.
pub(crate) fn vtos(v: Vec3) -> String {
    format!("'{:5.1} {:5.1} {:5.1}'", v.x, v.y, v.z)
}

/// Server-side level state, other than the entities.
#[derive(Resource, Debug)]
pub struct LevelState {
    /// The path of the map, e.g. `maps/e1m1.bsp`.
    map_path: String,

    /// The protocol that clients are sent messages in. Fixed for the level, like `sv.protocol`.
    protocol: &'static dyn NetProtocol,

    sound_precache: Precache,
    model_precache: Precache,
    /// One entry per lightstyle, up to the protocol's `max_lightstyles`.
    lightstyles: Vec<QcString>,

    /// Amount of time the current level has been active.
    time: Duration,

    /// Reliable messages sent to one client.
    frame_client_messages: HashMap<Entity, ServerMessageBuf>,

    /// Unreliable messages sent to all clients with the next snapshot.
    broadcast: ServerMessageBuf,

    /// Sounds sent with the next snapshot, to the clients that might be able to hear them.
    sounds: Vec<BufferedSound>,

    /// Persistent messages to append to the message sent to clients on sign-on.
    init: ServerMessageBuf,

    /// The maximum number of clients. Client entities are `1..=max_clients`.
    max_clients: usize,

    /// The client returned by `checkclient`
    ///
    /// Equivalent to `sv.lastcheck`.
    last_check_client: usize,

    /// When `last_check_client` was last changed
    ///
    /// Equivalent to `sv.lastchecktime`.
    last_check_time: Duration,

    /// The PVS of `last_check_client`'s eye position, from when it was chosen.
    ///
    /// Equivalent to `checkpvs`.
    check_pvs: bitvec::vec::BitVec,

    /// Whether QuakeC has already called `changelevel`.
    ///
    /// Subsequent calls to `changelevel` are ignored until the level
    /// actually changes.
    pub changelevel_issued: bool,

    /// Precached brush models with their own files (e.g. `maps/b_explob.bsp`) that are still
    /// loading. The level doesn't start until they're in its collision: see [`load_brush_model`].
    pending_brush_models: Vec<PendingBrushModel>,
}

/// A precached brush model with its own file, which is loading.
#[derive(Debug)]
struct PendingBrushModel {
    /// The model's precache index.
    index: usize,
    handle: Handle<Shared<Bsp>>,
}

/// An entity whose model was set (by `setmodel`) to the brush model with this precache index
/// before the model had loaded. Once it has, the entity is given the model's size, as `setmodel`
/// would have, unless `setsize` or `setmodel` was called since.
#[derive(Component, Debug, Clone, Copy)]
pub struct PendingModelBounds(usize);

/// Starts loading the precached model with index `index`, if it's a brush model with its own file
/// rather than one of the level's models, so that entities using it can collide with it.
///
/// Quake loads every model in `PF_precache_model`, but the server only needs the size and hulls
/// of brush models. Does nothing if the model is already loaded or loading.
pub fn load_brush_model(world: &mut World, index: usize) {
    // Index 1 is the level itself.
    if index <= 1 || world.resource::<LevelCollision>().model_bounds(index).is_some() {
        return;
    }
    let level = world.resource::<LevelState>();
    if level.brush_model_pending(index) {
        return;
    }
    let name = level.model_precache.get(index);
    let Some(name) = name.to_string_lossy() else {
        return;
    };
    if name.starts_with('*') || !name.to_ascii_lowercase().ends_with(".bsp") {
        return;
    }
    let handle = world.resource::<AssetServer>().load(name.into_owned());
    world
        .resource_mut::<LevelState>()
        .pending_brush_models
        .push(PendingBrushModel { index, handle });
}

impl LevelState {
    pub fn new(
        map_path: &str,
        max_clients: usize,
        models: &[world::model::Model],
        protocol: &'static dyn NetProtocol,
    ) -> LevelState {
        // Index 0 is reserved for "none".
        let limits = protocol.limits();
        let sound_precache = Precache::new(limits.max_sounds - 1);
        let mut model_precache = Precache::new(limits.max_models - 1);

        if let Err(e) = model_precache.precache(map_path) {
            error!("{e}");
        }

        for model in models.iter() {
            // "*0" is the null model
            if model.name() != "*0"
                && let Err(e) = model_precache.precache(model.name())
            {
                error!("{e}");
            }
        }

        LevelState {
            map_path: map_path.to_owned(),
            protocol,
            sound_precache,
            model_precache,
            frame_client_messages: default(),
            lightstyles: Vec::new(),
            time: Duration::from_secs(1),
            broadcast: default(),
            sounds: default(),
            init: default(),
            max_clients,
            last_check_client: 0,
            last_check_time: Duration::ZERO,
            check_pvs: default(),
            changelevel_issued: false,
            pending_brush_models: Vec::new(),
        }
    }

    /// Whether the brush model with precache index `index` is still loading (see
    /// [`load_brush_model`]).
    pub fn brush_model_pending(&self, index: usize) -> bool {
        self.pending_brush_models.iter().any(|pending| pending.index == index)
    }

    /// The number of models in the precache, not counting index 0.
    pub fn model_count(&self) -> usize {
        self.model_precache.iter().count()
    }

    /// The protocol that clients are sent messages in.
    pub fn protocol(&self) -> &'static dyn NetProtocol {
        self.protocol
    }

    pub fn sound_id(&self, name: QcString) -> Option<usize> {
        self.sound_precache.find(name)
    }

    pub fn model_id(&self, name: QcString) -> Option<usize> {
        self.model_precache.find(name)
    }

    /// Clears the broadcast messages, once they have been sent or if nobody will receive them.
    ///
    /// Messages to individual clients (`frame_client_messages`) are reliable, so they are kept
    /// until they are sent rather than cleared here.
    pub fn init_frame(&mut self) {
        self.broadcast.clear();
        self.sounds.clear();
    }

    /// Returns the precache index of a model.
    ///
    /// The empty model name is always index 0.
    ///
    /// Equivalent to `SV_ModelIndex`.
    fn model_index(&self, model_name: QcString) -> Result<usize, ServerError> {
        if model_name.is_null_or_empty() {
            return Ok(0);
        }

        self.model_precache
            .find(model_name.clone())
            .ok_or_else(|| ServerError::with_msg(format!("no precache: {}", model_name)))
    }
}

/// Access to the server state for code that may run QuakeC.
///
/// This holds `&mut World` rather than borrows of the individual components and resources, as
/// QuakeC can access anything. Borrows of components and resources must not be held across calls to
/// QuakeC.
pub struct ServerCtx<'w> {
    pub world: &'w mut World,
}

fn no_such_entity(entity: Entity) -> ServerError {
    ServerError::NoSuchEntity { entity, backtrace: Backtrace::capture() }
}

macro_rules! component_accessors {
    ($($get:ident, $get_mut:ident => $component:ty;)*) => {
        $(
            pub fn $get(&self, entity: Entity) -> Result<&$component, ServerError> {
                self.world.get::<$component>(entity).ok_or_else(|| no_such_entity(entity))
            }

            pub fn $get_mut(&mut self, entity: Entity) -> Result<Mut<'_, $component>, ServerError> {
                self.world.get_mut::<$component>(entity).ok_or_else(|| no_such_entity(entity))
            }
        )*
    };
}

impl<'w> ServerCtx<'w> {
    pub fn new(world: &'w mut World) -> Self {
        Self { world }
    }

    component_accessors! {
        phys, phys_mut => EntPhysics;
        render, render_mut => EntRender;
        callbacks, callbacks_mut => EntCallbacks;
        info, info_mut => EntInfo;
        player, player_mut => EntPlayer;
        ai, ai_mut => EntAi;
    }

    pub fn level(&self) -> &LevelState {
        self.world.resource::<LevelState>()
    }

    pub fn level_mut(&mut self) -> Mut<'_, LevelState> {
        self.world.resource_mut::<LevelState>()
    }

    /// The [`Server`] entity running the current level: the parent of its worldspawn.
    pub fn server(&self) -> Entity {
        self.world
            .get::<ChildOf>(self.worldspawn())
            .expect("Worldspawn should be a child of its server")
            .parent()
    }

    /// The registry of the server running the current level.
    pub fn registry(&self) -> &Registry {
        server_registry(self.world, self.server())
    }

    /// The entity of the client in `slot`, if the slot is occupied.
    pub fn client_entity(&self, slot: usize) -> Option<Entity> {
        self.world.get_resource::<Session>()?.persist.client_slots.get(slot)
    }

    /// The client in `slot`, if the slot is occupied.
    pub fn client(&self, slot: usize) -> Option<&Client> {
        self.world.get::<Client>(self.client_entity(slot)?)
    }

    /// The client in `slot`, if the slot is occupied.
    pub fn client_mut(&mut self, slot: usize) -> Option<Mut<'_, Client>> {
        let entity = self.client_entity(slot)?;
        self.world.get_mut::<Client>(entity)
    }

    pub fn rng(&mut self) -> Mut<'_, ServerRng> {
        self.world.resource_mut::<ServerRng>()
    }

    pub fn edicts(&self) -> &EdictTable {
        self.world.resource::<EdictTable>()
    }

    pub fn collision(&self) -> &LevelCollision {
        self.world.resource::<LevelCollision>()
    }

    /// The level's visibility data, if it has loaded.
    pub fn vis(&self) -> Option<&LevelVis> {
        self.world.get_resource::<LevelVis>()
    }

    /// Where `ent_id` sees from: its origin plus its `view_ofs`.
    pub fn view_origin(&self, ent_id: Entity) -> Result<Vec3, ServerError> {
        Ok(self.phys(ent_id)?.origin + self.player(ent_id)?.view_ofs)
    }

    pub fn worldspawn(&self) -> Entity {
        self.edicts().worldspawn()
    }

    pub fn globals(&self) -> &QcGlobals {
        let worldspawn = self.worldspawn();
        self.world.get::<QcGlobals>(worldspawn).expect("Worldspawn should have the globals")
    }

    pub fn globals_mut(&mut self) -> Mut<'_, QcGlobals> {
        let worldspawn = self.worldspawn();
        self.world.get_mut::<QcGlobals>(worldspawn).expect("Worldspawn should have the globals")
    }

    pub fn time(&self) -> Duration {
        self.level().time
    }

    /// Whether `entity` is an allocated QuakeC entity.
    pub fn exists(&self, entity: Entity) -> bool {
        self.world.get::<Edict>(entity).is_some()
    }

    /// The saved spawn parameters of the client controlling `entity`, if it is a client.
    pub fn client_spawn_params(&self, entity: Entity) -> Option<[f32; NUM_SPAWN_PARAMS]> {
        let slots = &self.world.get_resource::<Session>()?.persist.client_slots;
        slots
            .connected_clients()
            .filter_map(|(_, client)| self.world.get::<Client>(client))
            .find(|client| client.entity() == Some(entity))
            .map(|client| client.spawn_params)
    }

    pub fn edict(&self, entity: Entity) -> Result<u16, ServerError> {
        self.world.get::<Edict>(entity).map(|edict| edict.0).ok_or_else(|| no_such_entity(entity))
    }

    /// Whether `entity` is world.
    pub fn is_world(&self, entity: Entity) -> bool {
        entity == self.worldspawn()
    }

    /// Calls a function value of the level's script (e.g. an entity's `think`).
    pub fn call(&mut self, function: ScriptFn) -> Result<(), ServerError> {
        qc::call_fn(self.world, &function)
    }

    pub fn server_vars(&self) -> Result<ServerVars, ServerError> {
        Ok(cached_cvars(self.world, self.server())?)
    }

    pub fn player_vars(&self) -> Result<PlayerVars, ServerError> {
        Ok(cached_cvars(self.world, self.server())?)
    }

    pub fn point_contents_raw(&self, point: Vec3) -> BspLeafContents {
        self.collision().contents_at_point(point)
    }

    pub fn trace_entity_move(
        &self,
        entity: Entity,
        start: Vec3,
        min: Vec3,
        max: Vec3,
        end: Vec3,
        kind: CollideKind,
    ) -> Result<(Trace, Option<Entity>), ServerError> {
        Ok(self.collision().trace_entity_move(
            &world::ServerEnts,
            self.world,
            entity,
            start,
            min,
            max,
            end,
            kind,
        )?)
    }

    pub fn entity_is_stuck(&self, entity: Entity) -> Result<bool, ServerError> {
        Ok(self.collision().entity_is_stuck(&world::ServerEnts, self.world, entity)?)
    }

    /// Links an entity into the area tree, without touching triggers.
    pub fn link_raw(&mut self, entity: Entity) -> Result<(), ServerError> {
        self.world.resource_scope(|world, mut collision: Mut<LevelCollision>| {
            Ok(collision.link_entity(&world::ServerEnts, world, entity)?)
        })
    }

    pub fn unlink(&mut self, entity: Entity) -> Result<(), ServerError> {
        self.world.resource_scope(|world, mut collision: Mut<LevelCollision>| {
            Ok(collision.unlink_entity(&world::ServerEnts, world, entity)?)
        })
    }

    /// Allocates a new entity in the lowest free edict slot, with every field zero.
    ///
    /// Fails if every edict that the level's protocol can address is taken, like `ED_Alloc`.
    pub fn alloc_uninitialized(&mut self) -> Result<Entity, ServerError> {
        let max_edicts = self.level().protocol().limits().max_edicts;
        let edict = self
            .world
            .resource_mut::<EdictTable>()
            .vacant_slot(max_edicts)
            .ok_or(world::EntityError::NoVacantSlots)?;
        Ok(self.spawn_in_slot(edict))
    }

    /// Allocates the entity for a client, in one of the reserved slots.
    pub fn alloc_uninitialized_reserved(&mut self) -> Result<Entity, ServerError> {
        let edict = self.edicts().reserved_slot().ok_or(world::EntityError::NoVacantSlots)?;
        Ok(self.spawn_in_slot(edict))
    }

    fn spawn_in_slot(&mut self, edict: u16) -> Entity {
        let worldspawn = self.worldspawn();
        let entity =
            self.world.spawn((qc_entity_bundle(worldspawn, edict), QcOwnedBy(worldspawn))).id();
        assert_ne!(entity.to_bits(), 0, "Entities with all-zero bits can't be passed to QuakeC");
        self.world.resource_mut::<EdictTable>().occupy(edict, entity);
        entity
    }

    /// Unlinks an entity from the world and removes it.
    pub fn free(&mut self, entity: Entity) -> Result<(), ServerError> {
        let Some(&Edict(edict)) = self.world.get::<Edict>(entity) else {
            return Ok(());
        };

        self.unlink(entity)?;
        self.world.resource_mut::<EdictTable>().free(edict);
        self.world.despawn(entity);
        Ok(())
    }

    /// Returns whether `entity` is a client entity, i.e. in `1..=max_clients`.
    fn is_client_entity(&self, entity: Entity) -> bool {
        self.edict(entity).is_ok_and(|edict| (1..=self.level().max_clients as u16).contains(&edict))
    }

    /// Returns the buffer of reliable messages for the client controlling `entity`.
    ///
    /// Returns `None` if `entity` isn't a client entity.
    fn client_message(&mut self, entity: Entity) -> Option<Mut<'_, ServerMessageBuf>> {
        if !self.is_client_entity(entity) {
            return None;
        }

        Some(
            self.level_mut()
                .map_unchanged(|level| level.frame_client_messages.entry(entity).or_default()),
        )
    }

    pub fn entity_state(&self, entity: Entity) -> Option<EntityState> {
        world::entity::entity_state(self.render(entity).ok()?, self.phys(entity).ok()?)
    }

    pub fn is_networked(&self, entity: Entity) -> bool {
        self.render(entity).is_ok_and(|render| render.is_networked())
    }

    /// Writes `Damage` if QuakeC has recorded any damage taken by `ent_id` since the last call.
    fn write_damage(
        &mut self,
        ent_id: Entity,
        packet: &mut ServerMessageBuf,
    ) -> Result<(), ServerError> {
        let ai = self.ai(ent_id)?;
        let (take, save, inflictor) = (ai.dmg_take, ai.dmg_save, ai.dmg_inflictor);
        if take == 0. && save == 0. {
            return Ok(());
        }

        // The inflictor may have been removed since dealing the damage.
        let source = self
            .phys(inflictor)
            .map_or(Vec3::ZERO, |phys| phys.origin + 0.5 * (phys.mins + phys.maxs));

        packet.push(ServerCmd::Damage { armor: save as _, blood: take as _, source });

        let mut ai = self.ai_mut(ent_id)?;
        ai.dmg_take = 0.;
        ai.dmg_save = 0.;

        Ok(())
    }

    /// Writes the messages describing the client's own entity: `Damage` (if it took any),
    /// `SetAngle` (if QuakeC requested it with `fixangle`) and `PlayerData`.
    fn write_client_data(
        &mut self,
        ent_id: Entity,
        packet: &mut ServerMessageBuf,
    ) -> Result<(), ServerError> {
        self.write_damage(ent_id, packet)?;

        if self.player(ent_id)?.fixangle != 0. {
            packet
                .push(ServerCmd::SetAngle { angles: self.phys(ent_id)?.angles.to_array().into() });
            self.player_mut(ent_id)?.fixangle = 0.;
        }

        let player = self.player(ent_id)?;
        let phys = self.phys(ent_id)?;

        let view_ofs = player.view_ofs;
        let velocity = phys.velocity;
        let ideal_pitch = player.idealpitch;
        let punch_angle = player.punchangle;
        let items = player.items;
        let weapon_frame = player.weaponframe;
        let on_ground = phys.has_flag(world::EntityFlags::ON_GROUND);
        let water_level = phys.waterlevel;
        let armor = player.armorvalue;
        let health = player.health;
        let ammo = player.currentammo;
        let ammo_shells = player.ammo_shells;
        let ammo_nails = player.ammo_nails;
        let ammo_rockets = player.ammo_rockets;
        let ammo_cells = player.ammo_cells;
        let active_weapon = player.weapon;
        let weapon_name = player.weaponmodel.clone();
        let weapon_model_id = if weapon_name.is_null() {
            None
        } else {
            self.level().model_id(weapon_name).map(|m| m as _)
        };

        use crate::common::net::{DEFAULT_ALPHA, ItemFlags, PlayerData};

        packet.push(ServerCmd::PlayerData(PlayerData {
            on_ground,
            in_water: water_level >= 2.,
            view_height: Some(view_ofs.z),
            ideal_pitch: Some(ideal_pitch),
            punch_pitch: Some(punch_angle.x),
            velocity_x: Some(velocity.x),
            punch_yaw: Some(punch_angle.y),
            velocity_y: Some(velocity.y),
            punch_roll: Some(punch_angle.z),
            velocity_z: Some(velocity.z),
            items: ItemFlags::from_bits_truncate(items as _),
            weapon_frame: Some(weapon_frame as _),
            armor: Some(armor as _),
            weapon_model_id,
            health: health as _,
            ammo: ammo as _,
            ammo_shells: ammo_shells as _,
            ammo_nails: ammo_nails as _,
            ammo_rockets: ammo_rockets as _,
            ammo_cells: ammo_cells as _,
            active_weapon: active_weapon as _,
            // TODO: FitzQuake's weapon alpha, from the player's `alpha` field.
            weapon_alpha: DEFAULT_ALPHA,
        }));

        Ok(())
    }
}

/// Client commands, which run QuakeC.
impl ServerCtx<'_> {
    fn session_mut(&mut self) -> Mut<'_, Session> {
        self.world.resource_mut::<Session>()
    }

    pub fn clientcmd_prespawn(&mut self, slot: usize) -> anyhow::Result<()> {
        // A client that is already in its slot is reconnecting after a level change, and keeps
        // the spawn parms saved by `SetChangeParms`. Only run that function again on fresh
        // connections.
        if self.client(slot).is_some() {
            return Ok(());
        }

        let server = self.world.resource::<Session>().server;
        let occupied = self.world.resource_scope(|world, mut session: Mut<Session>| {
            session.persist.client_slots.occupy(world, server, slot)
        });
        if occupied.is_none() {
            bail!("No such client slot {slot}");
        }

        let set_new_parms = self.globals().set_new_parms.clone();
        self.call(set_new_parms)?;

        let parms = self.globals().parms();
        if let Some(mut client) = self.client_mut(slot) {
            client.spawn_params = parms;
        }

        Ok(())
    }

    /// Saves the state that carries over to the next level. Equivalent to `SV_SaveSpawnparms`.
    ///
    /// Copies `serverflags` into the session, and runs `SetChangeParms` for each active client to
    /// save its spawn parms.
    pub fn save_spawn_parms(&mut self) -> Result<(), ServerError> {
        let serverflags = self.globals().serverflags;
        self.session_mut().persist.serverflags = serverflags;

        // Collect these first, so that no borrow of `Session` is held while QuakeC runs.
        let clients = active_clients(self.world)
            .map(|(slot, _, active)| (slot, active.entity))
            .collect::<Vec<_>>();

        let worldspawn = self.worldspawn();
        let time = duration_to_f32(self.time());
        for (slot, entity) in clients {
            let mut globals = self.globals_mut();
            globals.self_ = entity;
            globals.world = worldspawn;
            globals.time = time;
            let set_change_parms = globals.set_change_parms.clone();
            self.call(set_change_parms)?;

            let parms = self.globals().parms();
            if let Some(mut client) = self.client_mut(slot) {
                client.spawn_params = parms;
            }
        }

        Ok(())
    }

    pub fn clientcmd_name(&mut self, slot: usize, name: QString) -> anyhow::Result<()> {
        if self.client(slot).is_none() {
            bail!("No such client {}", slot);
        }

        self.level_mut()
            .broadcast
            .push(ServerCmd::UpdateName { player_id: slot as _, new_name: name.clone() });

        if let Some(mut client) = self.client_mut(slot) {
            client.name = name;
        }

        Ok(())
    }

    // TODO: Spawn parameters
    pub fn clientcmd_spawn(&mut self, slot: usize) -> anyhow::Result<()> {
        if self.client(slot).is_none() {
            bail!("No such client {}", slot);
        }

        // TODO: Actually run spawn routines

        Ok(())
    }

    pub fn clientcmd_begin(&mut self, slot: usize) -> anyhow::Result<()> {
        // Like `Host_Spawn_f` for loaded games: the client's entity is fully set up already, so
        // `ClientConnect` and `PutClientInServer` aren't run.
        let restored = std::mem::take(&mut self.session_mut().restored);
        let restored_entity =
            if restored {
                let edict = u16::try_from(slot + 1)?;
                Some(self.edicts().get(edict).ok_or_else(|| {
                    anyhow::format_err!("The save has no entity for client {slot}")
                })?)
            } else {
                None
            };

        let client_entity = match restored_entity {
            Some(entity) => entity,
            None => self.alloc_uninitialized_reserved()?,
        };

        let spawn_params = {
            let Some(mut client) = self.client_mut(slot) else {
                bail!("No such client {}", slot);
            };

            // TODO: All players are currently privileged
            client.state = ClientSlotState::Active(ClientActive {
                _privileged: true,
                entity: client_entity,
                sent_baseline: Default::default(),
                cmd: MoveCmd::default(),
            });

            client.spawn_params
        };

        if restored_entity.is_some() {
            return Ok(());
        }

        let worldspawn = self.worldspawn();
        let time = duration_to_f32(self.time());

        let mut globals = self.globals_mut();
        globals.set_parms(spawn_params);
        globals.self_ = client_entity;
        globals.world = worldspawn;
        globals.time = time;
        let client_connect = globals.client_connect.clone();
        self.call(client_connect)?;

        let mut globals = self.globals_mut();
        globals.self_ = client_entity;
        globals.world = worldspawn;
        globals.time = time;
        let put_client_in_server = globals.put_client_in_server.clone();
        self.call(put_client_in_server)?;

        Ok(())
    }

    /// Handles one string command (e.g. `prespawn`, `begin`) sent by client `client_id`,
    /// writing any replies to `out_packet`.
    ///
    /// Malformed commands are logged and ignored, rather than treated as errors.
    pub fn handle_string_cmd(
        &mut self,
        client_id: usize,
        name: &str,
        args: &[CName],
        out_packet: &mut ServerMessageBuf,
    ) -> anyhow::Result<()> {
        // Like Quake, ignore any extra arguments.
        let warn_extra_args = |expected: usize| {
            if args.len() > expected {
                warn!("client {client_id}: ignoring extra arguments to `{name}`: {args:?}");
            }
        };

        match name {
            "prespawn" => {
                warn_extra_args(0);

                self.clientcmd_prespawn(client_id)?;

                out_packet.push(ServerCmd::SignOnStage { stage: SignOnStage::ClientInfo });
            }
            "name" => {
                warn_extra_args(1);

                let Some(new_name) = args.first() else {
                    warn!("client {client_id}: `name` requires an argument");
                    return Ok(());
                };

                self.clientcmd_name(client_id, new_name.as_str().to_owned().into())?;
            }
            "color" => {
                if args.len() != 2 {
                    warn!("client {client_id}: `color` requires 2 arguments, got {args:?}");
                    return Ok(());
                }

                warn!("TODO: Set color");
            }
            "spawn" => {
                self.clientcmd_spawn(client_id)?;

                out_packet.push(ServerCmd::SignOnStage { stage: SignOnStage::Begin });
            }
            "begin" => {
                warn_extra_args(0);

                self.clientcmd_begin(client_id)?;

                let Some(client_ent) = self.client(client_id).and_then(|c| c.entity()) else {
                    bail!("client {client_id} has no entity after `begin`");
                };

                // Like `Host_Spawn_f`, send the level's totals and progress. QuakeC keeps the
                // counts up to date with `svc_killedmonster` and `svc_foundsecret`, but the totals
                // are only sent here, and loaded games need the saved counts.
                let globals = self.globals();
                for (stat, value) in [
                    (ClientStat::TotalSecrets, globals.total_secrets),
                    (ClientStat::TotalMonsters, globals.total_monsters),
                    (ClientStat::FoundSecrets, globals.found_secrets),
                    (ClientStat::KilledMonsters, globals.killed_monsters),
                ] {
                    out_packet.push(ServerCmd::UpdateStat { stat, value: value as i32 });
                }

                // Like `Host_Spawn_f`, always tell the client where to look: it resets its view
                // angles for each level, and loaded games don't run `PutClientInServer` (which
                // sets `fixangle`). Roll is never sent, as a save can catch the player mid-roll
                // and nothing would correct it.
                let angles = self.phys(client_ent)?.angles;
                out_packet.push(ServerCmd::SetAngle {
                    angles: QAngles { pitch_deg: angles.x, yaw_deg: angles.y, roll_deg: 0. },
                });
                out_packet.push(ServerCmd::SetView { ent_id: self.edict(client_ent)? as _ });
                out_packet.push(ServerCmd::SignOnStage { stage: SignOnStage::Done });
            }
            _ => unreachable!("Only sign-on commands are handled here, see `is_sign_on_cmd`"),
        }

        Ok(())
    }

    /// Records a `ClientCmd::Move` from client `client_id`.
    ///
    /// The view angles, buttons and impulse are written to the player entity straight away, but
    /// the movement itself is stored and applied once per server frame by
    /// [`ServerCtx::client_think`]. Moves from clients which aren't active yet are ignored.
    ///
    /// Equivalent to `SV_ReadClientMove`
    pub fn handle_move(&mut self, client_id: usize, cmd: &ClientCmd) -> Result<(), ServerError> {
        let &ClientCmd::Move {
            // Client delta time appears to be unused in Quake.
            delta_time: _,
            angles,
            fwd_move,
            side_move,
            up_move,
            button_flags,
            impulse,
        } = cmd
        else {
            return Err(ServerError::with_msg(format!("not a move command: {cmd:?}")));
        };

        let entity = {
            let Some(mut client) = self.client_mut(client_id) else {
                return Ok(());
            };
            let ClientSlotState::Active(active) = &mut client.state else {
                return Ok(());
            };

            active.cmd =
                MoveCmd { forward: fwd_move as f32, side: side_move as f32, up: up_move as f32 };
            active.entity
        };

        let mut player = self.player_mut(entity)?;

        player.set_v_angle(angles.to_array().into());
        player.set_buttons(button_flags);
        // Empty impulse doesn't overwrite the existing one within a frame (this appears to be Quake's behaviour)
        if impulse != 0 {
            player.impulse = impulse as _;
        }

        Ok(())
    }
}

/// The registry used by `server`.
///
/// Panics if `server` has no registry, which can only happen if it wasn't spawned with
/// [`spawn_server`].
fn server_registry(world: &World, server: Entity) -> &Registry {
    registry_entity(world, server)
        .and_then(|registry| world.get::<Registry>(registry))
        .expect("Server entity should have a registry")
}

fn server_registry_mut(world: &mut World, server: Entity) -> Mut<'_, Registry> {
    let registry = registry_entity(world, server).expect("Server entity should have a registry");
    world.get_mut::<Registry>(registry).expect("Checked above")
}

/// Whether `name` is one of the commands clients send while signing on. These are handled by
/// [`ServerCtx::handle_string_cmd`] rather than the server's registry.
fn is_sign_on_cmd(name: &str) -> bool {
    matches!(name, "prespawn" | "name" | "color" | "spawn" | "begin")
}

pub mod systems {
    use std::sync::Arc;

    use bevy::{asset::LoadState, ecs::system::SystemState};
    use bevy_mod_scripting_qcvm::{QcEntity, QcWorldspawn};

    use crate::{
        common::{
            net::{ClientCmd, ClientMessage, GameType, ServerMessage, SignOnStage},
            script::{self, ScriptSchema},
        },
        server::{
            qc::{
                fields::QcFieldTable,
                globals::{QcGlobalTable, init_globals},
            },
            world::{EntitySolid, MoveKind, hull::BrushModel, model::Model},
        },
    };

    use super::*;

    /// Collects [`ClientMessage`]s every update, for [`recv_client_messages`] to handle on the
    /// next tick. Messages only last a couple of updates, and there may be several updates
    /// between ticks.
    pub fn queue_client_messages(
        mut messages: MessageReader<ClientMessage>,
        mut queue: ResMut<ClientMessageQueue>,
    ) {
        queue.0.extend(messages.read().map(|msg| (msg.client_id, msg.payload.clone())));
    }

    pub fn recv_client_messages(world: &mut World) {
        let messages = std::mem::take(&mut world.resource_mut::<ClientMessageQueue>().0);

        let protocol = current_protocol(world);
        let skip_protocol = world
            .get_resource::<Session>()
            .is_some_and(|session| skip_protocol(world, session.server));

        let mut out_packet = ServerMessageBuf::new();
        for (client_id, payload) in messages {
            for cmd in payload.decode(protocol, skip_protocol) {
                match cmd {
                    ClientCmd::StringCmd { cmd } => {
                        let Ok(cmds) = Cmd::parse_many(&cmd) else {
                            continue;
                        };
                        for cmd in cmds {
                            let Cmd(CmdName { name, trigger }, args) = &cmd;

                            if !world.contains_resource::<Session>() {
                                if !is_sign_on_cmd(name) {
                                    warn!("Unhandled client command: {name}");
                                }
                                continue;
                            }

                            if trigger.is_none() && is_sign_on_cmd(name) {
                                // Client input must never crash the server: log and carry on.
                                if let Err(e) = ServerCtx::new(world).handle_string_cmd(
                                    client_id,
                                    name,
                                    args,
                                    &mut out_packet,
                                ) {
                                    warn!("client {client_id}: `{name}` failed: {e:#}");
                                }
                                continue;
                            }

                            // Everything else runs on the server's registry, with the client
                            // as the caller so that the output goes back to it.
                            let Some(client) = ServerCtx::new(world).client_entity(client_id)
                            else {
                                warn!("client {client_id}: `{name}` sent before signing on");
                                continue;
                            };
                            world.trigger(RunCmd::new(client, cmd));
                        }
                    }
                    cmd @ ClientCmd::Move { .. } => {
                        if !world.contains_resource::<Session>() {
                            continue;
                        }

                        if let Err(e) = ServerCtx::new(world).handle_move(client_id, &cmd) {
                            warn!("client {client_id}: move failed: {e}");
                        }
                    }
                    other => {
                        warn!("TODO: Unimplemented command {:?}", other);
                    }
                }
            }
        }

        if !out_packet.is_empty()
            && let Some(session) = world.get_resource::<Session>()
        {
            // TODO: Should not hard-code client id 0: replies should go to the client that sent
            //       the command (needs multi-client support).
            let payload = server_payload(world, session.server, out_packet);
            world.write_message(ServerMessage {
                client_id: 0,
                kind: MessageKind::Reliable,
                payload,
            });
        }
    }

    /// Sends the output of commands to whoever ran them: a client that sent the command gets it as
    /// a `print`, like `SV_ClientPrintf`, and the server's own console output goes to its host.
    #[expect(clippy::type_complexity, reason = "Factoring out `SystemState`s is too messy")]
    pub fn server_talkback(
        world: &mut World,
        state: &mut SystemState<(
            MessageReader<CommandOutput>,
            MessageReader<ConsolePrint>,
            MessageReader<UnhandledCmd>,
            Query<(&Client, &ChildOf)>,
            Query<(), With<Server>>,
            MessageWriter<ServerEvent>,
        )>,
    ) {
        let Ok((mut outputs, mut prints, mut unhandled, clients, servers, mut server_events)) =
            state.get_mut(world)
        else {
            return;
        };

        let outputs = outputs
            .read()
            .map(|out| {
                let mut text = QString::from(out.output.as_bytes().to_vec());
                text.push_bytes(b"\n");
                (out.caller, text, out.output_ty)
            })
            .chain(prints.read().map(|print| (print.console, print.text.clone(), print.ty)))
            .chain(unhandled.read().map(|UnhandledCmd { caller, cmd }| {
                let text = format!("Unknown command \"{}\"\n", cmd.0);
                (*caller, QString::from(text), OutputType::Console)
            }));

        let mut client_prints = Vec::new();
        for (caller, text, ty) in outputs {
            if let Ok((client, child_of)) = clients.get(caller) {
                client_prints.push((child_of.parent(), client.slot, text));
            } else if servers.contains(caller) {
                server_events.write(ServerEvent::ConsoleOutput { server: caller, text, ty });
            }
        }

        for (server, client_id, text) in client_prints {
            let payload = server_payload(world, server, ServerCmd::Print { text }.into());
            world.write_message(ServerMessage { client_id, kind: MessageKind::Reliable, payload });
        }
    }

    pub fn advance_pending_level(world: &mut World) {
        if let Err(e) = try_advance_pending_level(world) {
            error!("Failed loading level: {e:#}");
            let server = world.resource::<PendingLevel>().server;
            end_session(world);
            world.write_message(ServerEvent::LevelFailed { server });
        }
    }

    /// Removes everything from the previous level.
    fn despawn_level(world: &mut World) {
        // Only despawn this level's VM: other VMs (e.g. the client's CSQC on a listen server)
        // share the world. Despawning worldspawn detaches its script, and despawns every entity
        // that it owns.
        if let Some(tables) = world.get_resource::<QcTables>() {
            let worldspawn = tables.worldspawn;
            world.despawn(worldspawn);
        }
        if let Some(pending) = world.get_resource::<PendingLevel>()
            && let Some(worldspawn) = pending.worldspawn
        {
            world.despawn(worldspawn);
        }

        world.remove_resource::<QcTables>();
        world.remove_resource::<EdictTable>();
        world.remove_resource::<LevelState>();
        world.remove_resource::<LevelCollision>();
        world.remove_resource::<LevelVis>();
        world.remove_resource::<ServerRng>();
    }

    fn try_advance_pending_level(world: &mut World) -> anyhow::Result<()> {
        let pending = world.resource::<PendingLevel>();
        let asset_server = world.resource::<AssetServer>();
        for (name, state) in [
            (pending.map_name.as_str(), asset_server.load_state(&pending.bsp)),
            ("progs.dat", asset_server.load_state(&pending.progs)),
        ] {
            if let LoadState::Failed(e) = state {
                bail!("Failed loading {name}: {e}");
            }
        }

        if !world.resource::<Assets<Shared<Bsp>>>().contains(&pending.bsp)
            || !world.resource::<Assets<ScriptAsset>>().contains(&pending.progs)
        {
            return Ok(());
        }

        let progs = pending.progs.clone();

        // Attach the VM to a new worldspawn. Each worldspawn gets its own context, so each level
        // gets fresh globals, as Quake does.
        let worldspawn = match pending.worldspawn {
            Some(worldspawn) => worldspawn,
            None => {
                despawn_level(world);

                let server = world.resource::<PendingLevel>().server;
                let worldspawn = script::qc::spawn_vm(
                    world,
                    progs,
                    qc::vm_config(),
                    (qc::server_storage(), Name::new("Server worldspawn"), ChildOf(server)),
                );
                assert_ne!(worldspawn.to_bits(), 0);
                world.resource_mut::<PendingLevel>().worldspawn = Some(worldspawn);
                worldspawn
            }
        };

        let Some(schema) = world.get::<ScriptSchema>(worldspawn).cloned() else {
            // Not loaded yet.
            return Ok(());
        };

        let mut pending = world.remove_resource::<PendingLevel>().expect("Checked above");
        let bsp = world.resource::<Assets<Shared<Bsp>>>().get(&pending.bsp).expect("Checked above");

        let models = BrushModel::from_bsp_data(&bsp.data)?
            .into_iter()
            .enumerate()
            .map(|(i, model)| Model::from_brush_model(format!("*{i}"), model).cast())
            .collect::<Vec<_>>();
        let entmap = bsp.data.entities.clone();
        let vis = LevelVis::new(bsp.data.clone());

        let server = pending.server;
        let seed = server_registry(world, server).read_cvar::<u64>("sv_seed").unwrap_or_default();

        world.insert_resource(ServerRng::new(seed));
        world.insert_resource(EdictTable::new(worldspawn, MAX_CLIENTS));
        world
            .entity_mut(worldspawn)
            .insert((qc_entity_bundle(worldspawn, 0), QcGlobals::new(worldspawn)));

        let persist = pending.persist.take().unwrap_or_else(|| SessionPersistent::new(MAX_CLIENTS));
        // Carried-over clients have to sign on again: their entities belonged to the old level.
        for (_, client) in persist.client_slots.connected_clients().collect::<Vec<_>>() {
            if let Some(mut client) = world.get_mut::<Client>(client) {
                client.state = ClientSlotState::Connecting;
            }
        }

        let globals = QcGlobalTable::default();
        init_globals(world, &schema, worldspawn, &globals);
        let qc_entity_component = world.register_component::<QcEntity>();
        let qc_worldspawn_component = world.register_component::<QcWorldspawn>();
        let fields = QcFieldTable::new(&schema.fields, worldspawn);
        world.insert_resource(QcTables {
            gravity: fields.handle("gravity"),
            fields: Arc::new(fields),
            globals: Arc::new(globals),
            worldspawn,
            qc_entity_component,
            qc_worldspawn_component,
        });
        let protocol = level_protocol(world, server);
        {
            // Quake sets either `coop` or `deathmatch`, not both.
            let registry = server_registry(world, server);
            let coop = registry.read_cvar::<f32>("coop").unwrap_or_default();
            let deathmatch = if coop != 0. {
                0.
            } else {
                registry.read_cvar::<f32>("deathmatch").unwrap_or_default()
            };
            let mapname = std::path::Path::new(&pending.map_name)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();

            let frametime = duration_to_f32(world.resource::<clock::ServerClock>().tick());
            let mut globals = world.get_mut::<QcGlobals>(worldspawn).expect("Inserted above");
            globals.frametime = frametime;
            globals.serverflags = persist.serverflags;
            globals.mapname = QcString::from(mapname.as_str());
            globals.coop = coop;
            globals.deathmatch = deathmatch;
        }

        world.insert_resource(LevelState::new(&pending.map_name, MAX_CLIENTS, &models, protocol));

        // generate world entity
        let world_model_name = QcString::from(pending.map_name.as_str());
        world.insert_resource(LevelCollision::new(models));
        world.insert_resource(vis);
        {
            let mut ctx = ServerCtx::new(world);
            let mut render = ctx.render_mut(worldspawn)?;
            render.model = world_model_name;
            render.modelindex = 1.;
            let mut phys = ctx.phys_mut(worldspawn)?;
            phys.set_solid(EntitySolid::Bsp);
            phys.movetype = MoveKind::Push as u32 as f32;
        }

        let restored = match pending.restore.take() {
            Some(save) => {
                save::restore(world, save)?;
                true
            }
            None => {
                ServerCtx::new(world).spawn_map_entities(&entmap)?;
                false
            }
        };

        world.insert_resource(Session { server, persist, state: SessionState::Loading, restored });

        Ok(())
    }

    /// Adds the precached brush models that have finished loading to the level's collision (see
    /// [`load_brush_model`]), and gives the entities that were waiting for them their size.
    pub fn install_brush_models(world: &mut World) {
        let pending = std::mem::take(&mut world.resource_mut::<LevelState>().pending_brush_models);
        let mut still_pending = Vec::new();
        for pending in pending {
            let name = world.resource::<LevelState>().model_precache.get(pending.index);
            let model = match world.resource::<AssetServer>().load_state(&pending.handle) {
                LoadState::Failed(e) => {
                    error!("Failed loading model {name}: {e}");
                    None
                }
                _ => match world.resource::<Assets<Shared<Bsp>>>().get(&pending.handle) {
                    None => {
                        still_pending.push(pending);
                        continue;
                    }
                    Some(bsp) => match BrushModel::from_bsp_data(&bsp.data) {
                        Ok(models) => models.into_iter().next(),
                        Err(e) => {
                            error!("Failed loading model {name}: {e}");
                            None
                        }
                    },
                },
            };
            if let Some(model) = model {
                let name = name.to_string_lossy().unwrap_or_default().into_owned();
                world
                    .resource_mut::<LevelCollision>()
                    .insert_model(pending.index, Model::from_brush_model(name, model));
            }
            set_pending_bounds(world, pending.index);
        }
        world.resource_mut::<LevelState>().pending_brush_models = still_pending;
    }

    /// Gives the entities that are waiting for the model with precache index `index` its size, or
    /// leaves them with the size they have if it failed to load.
    fn set_pending_bounds(world: &mut World, index: usize) {
        let waiting = world
            .query::<(Entity, &PendingModelBounds)>()
            .iter(world)
            .filter(|(_, pending)| pending.0 == index)
            .map(|(entity, _)| entity)
            .collect::<Vec<_>>();
        let bounds = world.resource::<LevelCollision>().model_bounds(index);
        let mut ctx = ServerCtx::new(world);
        for entity in waiting {
            ctx.world.entity_mut(entity).remove::<PendingModelBounds>();
            let Some((mins, maxs)) = bounds else {
                continue;
            };
            let result = ctx
                .phys_mut(entity)
                .map(|mut phys| phys.set_min_max_size(mins, maxs))
                .and_then(|()| ctx.link_entity(entity, false));
            if let Err(e) = result {
                error!("Failed setting the size of {entity}: {}", Report::from_error(e));
            }
        }
    }

    pub fn server_spawn(world: &mut World) {
        if let Err(e) = try_server_spawn(world) {
            error!("Failed spawning server: {}", Report::from_error(e));
            let server = world.resource::<Session>().server;
            end_session(world);
            world.write_message(ServerEvent::LevelFailed { server });
        }
    }

    fn try_server_spawn(world: &mut World) -> Result<(), ServerError> {
        if !world.resource::<Session>().loading() {
            return Ok(());
        }

        // Physics needs the collision of every brush model that's been precached.
        if !world.resource::<LevelState>().pending_brush_models.is_empty() {
            return Ok(());
        }

        /// The length of each settle frame, `host_frametime` in `sv_init.c`, whatever the tick.
        ///
        /// QuakeC relies on this: e.g. `func_door` links doors into teams 0.1 seconds after it
        /// spawns, and a door used before then silently does nothing.
        const SETTLE_FRAME_TIME: Duration = Duration::from_millis(100);

        // In `sv_init.c` there is a comment saying to run physics twice before starting the server
        // properly to "allow everything to settle". Restored levels have settled already.
        let settle_frames = if world.resource::<Session>().restored { 0 } else { 2 };
        for _ in 0..settle_frames {
            let clients = active_client_entities(world);
            for (ent, err) in ServerCtx::new(world).physics(&clients, SETTLE_FRAME_TIME)? {
                error!("Failed running frame for {ent}: {}", Report::from_error(err));
            }
        }

        // Nothing broadcast while loading is sent to clients.
        world.resource_mut::<LevelState>().init_frame();

        world.resource_mut::<Session>().state = SessionState::Active;

        let coop = ServerCtx::new(world).registry().read_cvar::<f32>("coop").unwrap_or_default();
        let game_type = if coop != 0. { GameType::CoOp } else { GameType::Deathmatch };

        // Set the message sent to the client from QuakeC
        let level_title = {
            let ctx = ServerCtx::new(world);
            ctx.info(ctx.worldspawn())?.message.as_bytes().unwrap_or_default().to_vec().into()
        };

        let session = world.resource::<Session>();
        let level = world.resource::<LevelState>();

        let mut packet = ServerMessageBuf::new();

        packet.push(ServerCmd::ServerInfo {
            max_clients: session.max_clients() as _,
            game_type,
            message: level_title,
            model_precache: level
                .model_precache
                .iter()
                .filter_map(|s| s.to_string_lossy().map(|s| s.into_owned()))
                .collect(),
            sound_precache: level
                .sound_precache
                .iter()
                .filter_map(|s| s.to_string_lossy().map(|s| s.into_owned()))
                .collect(),
        });

        let max_lightstyles = level.protocol.limits().max_lightstyles;
        for (id, style) in level.lightstyles.iter().enumerate().take(max_lightstyles) {
            if let Some(bytes) = style.as_bytes()
                && !bytes.is_empty()
            {
                packet.push(ServerCmd::LightStyle { id: id as _, value: bytes.to_vec().into() });
            }
        }

        packet.push(ServerCmd::SignOnStage { stage: SignOnStage::Prespawn });

        packet.append(&level.init);

        let payload = server_payload(world, session.server, packet);
        world.write_message(ServerMessage { client_id: 0, kind: MessageKind::Reliable, payload });

        Ok(())
    }

    pub fn server_update(
        world: &mut World,
        // Kept between updates so that their allocations are reused.
        mut entity_cache: Local<Vec<(u16, Entity)>>,
        mut spare_baseline: Local<Box<BitSet>>,
        mut pvs: Local<bitvec::vec::BitVec>,
        mut audible: Local<bitvec::vec::BitVec>,
    ) {
        {
            let session = world.resource::<Session>();
            if session.loading()
                || cached_cvars::<PauseVars>(world, session.server).unwrap().paused != 0
                || host_paused(
                    world.get::<host::LocalPause>(session.server),
                    &session.persist.client_slots,
                )
            {
                return;
            }
        }

        if active_clients(world).next().is_none() {
            world.resource_mut::<LevelState>().init_frame();
            return;
        }

        let send_diff = match world.resource::<Session>().state {
            SessionState::Active => {
                let clients = active_client_entities(world);
                let delta = world.resource::<clock::ServerClock>().tick();
                match ServerCtx::new(world).physics(&clients, delta) {
                    Ok(map) => {
                        for (ent, err) in map {
                            error!("Failed running frame for {ent}: {}", Report::from_error(err));
                        }

                        true
                    }
                    Err(e) => {
                        error!("Failed running frame: {}", Report::from_error(e));
                        false
                    }
                }
            }
            _ => false,
        };

        // Physics runs every tick, but clients are only sent the results every so often.
        if !send_diff || !world.resource_mut::<clock::ServerClock>().take_snapshot_due() {
            return;
        }

        let server = world.resource::<Session>().server;

        // Slots which were freed or reused since the last update need a fresh baseline.
        let recycled = world.resource_mut::<EdictTable>().take_recycled().collect::<Vec<_>>();
        // TODO: Stop hardcoding `8` for max players
        let clients = active_clients(world)
            .map(|(slot, client, _)| (slot, client))
            .collect::<ArrayVec<_, 8>>();

        for &(_, client) in &clients {
            if let Some(mut client) = world.get_mut::<Client>(client)
                && let ClientSlotState::Active(active) = &mut client.state
            {
                for &edict in &recycled {
                    active.sent_baseline.remove(edict as usize);
                }
            }
        }

        for (client_id, client) in clients {
            // The set is swapped with the spare one while it's updated, and swapped back once
            // the client has been written to.
            let client_entity = {
                let Some(mut client) = world.get_mut::<Client>(client) else {
                    continue;
                };
                let ClientSlotState::Active(active) = &mut client.state else {
                    continue;
                };
                std::mem::swap(&mut active.sent_baseline, &mut *spare_baseline);
                active.entity
            };
            let sent_baseline = &mut *spare_baseline;

            let mut ctx = ServerCtx::new(world);

            // Reliable messages are kept until they are sent.
            let mut packet =
                ctx.level_mut().frame_client_messages.remove(&client_entity).unwrap_or_default();

            packet.push(ServerCmd::Time { time: duration_to_f32(ctx.time()) });

            entity_cache.clear();
            entity_cache.extend(
                ctx.edicts().iter().filter(|(edict, _)| !sent_baseline.contains(*edict as usize)),
            );

            // Only mark a baseline as sent once it has actually been written, so entities
            // which aren't networked yet (no model) get one when they become
            // networked.
            for (edict, entity) in entity_cache.drain(..) {
                if ctx.is_networked(entity)
                    && let Some(state) = ctx.entity_state(entity)
                {
                    packet.push(state.spawn_baseline(edict as _));
                    // TODO: This is leftover from when we had `new_entities`, we need to
                    // reimplement it properly since this will break if we have multiple clients.
                    if let Some(mut baseline) = ctx.world.get_mut::<qc::fields::Baseline>(entity) {
                        baseline.0 = state;
                    }
                    sent_baseline.insert(edict as usize);
                }
            }

            // Like `SV_WriteEntitiesToClient`, only entities in the PVS around the client's eye
            // are sent. Clients (including vanilla ones) hide entities that weren't in a frame,
            // and show them again without interpolating when they're next sent.
            let no_vis =
                cached_cvars::<VisVars>(ctx.world, ctx.server()).is_ok_and(|vars| vars.no_vis != 0);
            let vis = match (no_vis, ctx.vis(), ctx.view_origin(client_entity)) {
                (false, Some(vis), Ok(org)) => {
                    vis.fat_pvs(org, &mut pvs);
                    Some(vis)
                }
                _ => None,
            };

            // Skip world entity
            entity_cache.extend(ctx.edicts().range(1..));
            for (edict, entity) in entity_cache.drain(..) {
                // Never send an update for an entity the client has no baseline for.
                if !sent_baseline.contains(edict as usize) {
                    continue;
                }

                // Like `SV_WriteEntitiesToClient`, the client's own entity is always sent, even
                // without a model (e.g. during intermission, where QuakeC sets `modelindex = 0`
                // and moves the player to the intermission spot in the same frame).
                if entity != client_entity {
                    if !ctx.is_networked(entity) {
                        continue;
                    }

                    if let Some(vis) = vis
                        && let Ok(phys) = ctx.phys(entity)
                        && !vis.box_visible(phys.absmin, phys.absmax, &pvs)
                    {
                        continue;
                    }
                }

                let Some(state) = ctx.entity_state(entity) else {
                    continue;
                };

                let Some(baseline) = ctx.world.get::<qc::fields::Baseline>(entity) else {
                    continue;
                };

                let update = state.make_update(edict as _, &baseline.0);

                // We send a `FastUpdate` even if the update is empty, as the client hides any
                // entity that isn't in a frame.
                packet.push(ServerCmd::FastUpdate(update));
            }

            if ctx.exists(client_entity)
                && let Err(e) = ctx.write_client_data(client_entity, &mut packet)
            {
                warn!("Failed to write client data for {client_entity}: {e}");
            }

            // We add broadcast packets at the end to ensure that entities can spawn before
            // broadcasted events related to those entities
            let level = ctx.level();
            packet.append(&level.broadcast);

            // The listener's audible set is only needed if a sound might be culled. If the
            // client's eye position isn't known, or culling is disabled, every sound is sent.
            let cull_sounds = if !no_vis
                && level.sounds.iter().any(|sound| sound.cull)
                && let (Some(vis), Ok(org)) = (ctx.vis(), ctx.view_origin(client_entity))
            {
                vis.fat_audible(org, &mut audible);
                true
            } else {
                false
            };
            for sound in &level.sounds {
                let hearable = !cull_sounds
                    || !sound.cull
                    || crate::common::world::vis::Vis::hearable(&sound.audible, &audible);
                if hearable {
                    packet.push(sound.cmd.clone());
                }
            }

            if let Some(mut client) = world.get_mut::<Client>(client)
                && let ClientSlotState::Active(active) = &mut client.state
            {
                std::mem::swap(&mut active.sent_baseline, &mut *spare_baseline);
            }

            let payload = server_payload(world, server, packet);
            world.write_message(ServerMessage {
                client_id,
                kind: MessageKind::Unreliable,
                payload,
            });
        }

        // Every client has been sent these now.
        world.resource_mut::<LevelState>().init_frame();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::TICK_RATE;

    fn assert_approx_eq(a: f32, b: f32) {
        const SLOP_FACTOR: f32 = 1e-5;

        assert!((a - b).abs() < SLOP_FACTOR, "{a} != {b}");
    }

    #[test]
    fn host_pause_only_applies_to_a_lone_host_client() {
        let mut world = World::new();
        let server = world.spawn(Server).id();
        let pause = host::LocalPause { client_id: 0 };

        let mut slots = ClientSlots::new(4);
        assert!(!host_paused(Some(&pause), &slots));

        slots.occupy(&mut world, server, 0);
        assert!(host_paused(Some(&pause), &slots));
        assert!(!host_paused(None, &slots));
        assert!(!host_paused(Some(&host::LocalPause { client_id: 1 }), &slots));

        slots.occupy(&mut world, server, 2);
        assert!(!host_paused(Some(&pause), &slots));
    }

    #[test]
    fn friction_scale_matches_quake() {
        // Above stop speed, `control == speed`: 320 - 0.05 * 320 * 4 = 256.
        assert_approx_eq(super::friction_scale(320., 4., 100., TICK_RATE), 256. / 320.);

        // With edgefriction 2: 320 - 0.05 * 320 * 8 = 192.
        assert_approx_eq(super::friction_scale(320., 8., 100., TICK_RATE), 192. / 320.);

        // Below stop speed, `control == stop_speed`: 50 - 0.05 * 100 * 4 = 30.
        assert_approx_eq(super::friction_scale(50., 4., 100., TICK_RATE), 30. / 50.);

        // Friction never reverses the direction of movement.
        assert_approx_eq(super::friction_scale(10., 4., 100., TICK_RATE), 0.);

        // Stationary (should have friction scale of 1).
        assert_approx_eq(super::friction_scale(0., 4., 100., TICK_RATE), 1.);
    }

    fn assert_approx_eq_v3(a: Vec3, b: Vec3) {
        assert!(a.abs_diff_eq(b, 1e-3), "{a} != {b}");
    }

    #[test]
    fn wall_friction_matches_quake() {
        // The wall faces +x, so the player is on its +x side.
        let normal = Vec3::X;
        let velocity = Vec3::new(-100., 200., -50.);

        // Facing straight into the wall: d = -1 + 0.5. The into-wall part is removed and the
        // horizontal speed along the wall is halved, but falling speed is unchanged.
        let into_wall = super::wall_friction(velocity, -Vec3::X, normal);
        assert_approx_eq_v3(into_wall, Vec3::new(0., 100., -50.));

        // Facing mostly along the wall (d = -0.4 + 0.5 >= 0), so there is no extra friction.
        let along = Vec3::new(-0.4, 0.84f32.sqrt(), 0.);
        assert_eq!(super::wall_friction(velocity, along, normal), velocity);
    }

    #[test]
    fn water_move_matches_quake() {
        const MAX_SPEED: f32 = 320.;
        const FRICTION: f32 = 4.;
        const ACCEL: f32 = 10.;

        // Looking straight up.
        let view = AngleVectors { forward: Vec3::Z, right: Vec3::X, up: -Vec3::Y };
        let swim = |velocity, forward, up| {
            let cmd = MoveCmd { forward, side: 0., up };
            super::water_move(velocity, &view, &cmd, MAX_SPEED, FRICTION, ACCEL, TICK_RATE)
        };

        // With no input, sink: wishspeed = 60 * 0.7 = 42, so accelerate by 10 * 42 * 0.05 = 21.
        assert_approx_eq_v3(swim(Vec3::ZERO, 0., 0.), Vec3::new(0., 0., -21.));

        // Swimming up with `upmove`: wishspeed = 200 * 0.7 = 140, accelerating by 70.
        assert_approx_eq_v3(swim(Vec3::ZERO, 0., 200.), Vec3::new(0., 0., 70.));

        // Swimming forward follows the view, which here is straight up.
        assert_approx_eq_v3(swim(Vec3::ZERO, 200., 0.), Vec3::new(0., 0., 70.));

        // Friction is applied to the whole speed, and the result (256) is already above the
        // wished-for speed (42), so there is no acceleration: 320 - 0.05 * 320 * 4 = 256.
        assert_approx_eq_v3(swim(Vec3::X * 320., 0., 0.), Vec3::X * 256.);

        // Holding forward faster than `sv_maxspeed` settles at 0.7 * `sv_maxspeed`.
        let mut velocity = Vec3::ZERO;
        for _ in 0..200 {
            velocity = swim(velocity, 400., 0.);
        }
        assert_approx_eq_v3(velocity, Vec3::Z * 0.7 * MAX_SPEED);
    }

    #[test]
    fn accelerate_matches_quake() {
        const DT: f32 = TICK_RATE;

        // On the ground, accelerate towards 320 by at most `sv_accelerate * dt * wishspeed` (160).
        let vel = super::accelerate(Vec3::ZERO, Vec3::X, 320., 10. * DT * 320.);
        assert_eq!(vel, Vec3::new(160., 0., 0.));
        let vel = super::accelerate(vel, Vec3::X, 320., 10. * DT * 320.);
        assert_eq!(vel, Vec3::new(320., 0., 0.));

        // Already at the wish speed: no change.
        assert_eq!(super::accelerate(vel, Vec3::X, 320., 160.), vel);

        // In the air, the wish speed is capped at 30, but the acceleration uses the full wish speed.
        let vel = super::accelerate(Vec3::new(0., 300., 0.), Vec3::X, 30., 10. * DT * 320.);
        assert_eq!(vel, Vec3::new(30., 300., 0.));
    }

    #[test]
    fn damage_is_sent_once() {
        use super::qc::fields::{EntAi, EntPhysics, qc_entity_bundle};

        let mut world = World::new();
        let worldspawn = world.spawn_empty().id();
        let player = world.spawn(qc_entity_bundle(worldspawn, 1)).id();
        let inflictor = world.spawn(qc_entity_bundle(worldspawn, 2)).id();

        let mut phys = world.get_mut::<EntPhysics>(inflictor).unwrap();
        phys.origin = Vec3::new(10., 20., 30.);
        phys.mins = Vec3::new(-16., -16., -24.);
        phys.maxs = Vec3::new(16., 16., 40.);

        let mut ai = world.get_mut::<EntAi>(player).unwrap();
        ai.dmg_take = 12.;
        ai.dmg_save = 5.;
        ai.dmg_inflictor = inflictor;

        let mut ctx = ServerCtx::new(&mut world);
        let mut packet = ServerMessageBuf::new();
        ctx.write_damage(player, &mut packet).unwrap();

        let expected = ServerMessageBuf::from(ServerCmd::Damage {
            armor: 5,
            blood: 12,
            source: Vec3::new(10., 20., 38.),
        });
        assert_eq!(packet, expected);

        packet.clear();
        ctx.write_damage(player, &mut packet).unwrap();
        assert!(packet.is_empty());
    }

    #[test]
    fn ftos_vtos_match_quake() {
        assert_eq!(super::ftos(5.), "5");
        assert_eq!(super::ftos(-12.), "-12");
        assert_eq!(super::ftos(0.), "0");
        assert_eq!(super::ftos(5.5), "  5.5");
        assert_eq!(super::ftos(-0.25), " -0.2");
        assert_eq!(super::vtos(Vec3::new(1., -2.5, 100.)), "'  1.0  -2.5 100.0'");
    }
}

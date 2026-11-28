use std::path::PathBuf;

use bevy::prelude::*;
use clap::Parser;

use std::fmt::Write as _;

use bevy_mod_commands::{CmdRegistry, ExecResult, RegisterCmdExt, registry_entity};

use super::*;

pub fn register_commands(server: &mut EntityWorldMut) {
    server
        .command(cmd_map)
        .command(cmd_changelevel)
        .command(cmd_restart)
        .command(cmd_tickrate)
        .command(cmd_reset)
        .command(cmd_reset_all);
}

#[derive(Parser)]
#[command(name = "reset", about = "Reset a cvar to its initial value")]
struct Reset {
    #[arg(required = true)]
    cvars: Vec<String>,
}

#[derive(Parser)]
#[command(name = "resetall", about = "Reset all cvars to their initial values")]
struct ResetAll;

fn cmd_reset(
    In((caller, Reset { cvars })): In<(Entity, Reset)>,
    mut registries: CmdRegistry,
) -> ExecResult {
    let Some(mut registry) = registries.get_mut(caller) else {
        return default();
    };

    let mut out = String::new();
    for name in cvars {
        if let Err(e) = registry.reset_cvar(name) {
            writeln!(&mut out, "{e}").unwrap();
        }
    }

    out.into()
}

fn cmd_reset_all(In((caller, ResetAll)): In<(Entity, ResetAll)>, mut registries: CmdRegistry) {
    if let Some(mut registry) = registries.get_mut(caller) {
        registry.reset_all();
    }
}

/// The [`Server`] that a command was run on, given the command's caller: the server itself, or
/// one of its clients.
fn caller_server(world: &World, caller: Entity) -> Option<Entity> {
    registry_entity(world, caller).filter(|&server| world.get::<Server>(server).is_some())
}

#[derive(Parser)]
#[command(name = "sys_ticrate", about = "Set the frame time for the server")]
struct Tickrate {
    tick_rate: f32,
}

fn cmd_tickrate(
    In((_, Tickrate { tick_rate })): In<(Entity, Tickrate)>,
    mut clock: ResMut<clock::ServerClock>,
) -> ExecResult {
    match Duration::try_from_secs_f32(tick_rate) {
        Ok(tick) => clock.set_tick(tick),
        Err(e) => return format!("Invalid tick rate {tick_rate}: {e}").into(),
    }
    default()
}

#[derive(Parser)]
#[command(name = "map", about = "Load and start a new map")]
struct Map {
    map_name: PathBuf,
}

fn cmd_map(In((caller, Map { map_name })): In<(Entity, Map)>, world: &mut World) -> ExecResult {
    let Some(server) = caller_server(world, caller) else {
        return "`map` must be run on a server".into();
    };

    // A fresh session: clients reconnect with new spawn parms, and `serverflags` is reset.
    end_session(world);
    start_level(world, server, map_path(map_name), None);

    default()
}

#[derive(Parser)]
#[command(
    name = "changelevel",
    about = "Move to a new level, keeping the players' items and stats"
)]
struct Changelevel {
    map_name: PathBuf,
}

/// Equivalent to `Host_Changelevel_f`.
fn cmd_changelevel(
    In((caller, Changelevel { map_name })): In<(Entity, Changelevel)>,
    world: &mut World,
) -> ExecResult {
    if caller_server(world, caller).is_none()
        || !world.contains_resource::<Session>()
        || !world.contains_resource::<LevelState>()
    {
        return "Only the server may changelevel".into();
    }

    if let Err(e) = ServerCtx::new(world).save_spawn_parms() {
        error!("changelevel: failed saving spawn parms: {e}");
    }

    let session = world.remove_resource::<Session>().expect("Checked above");
    start_level(world, session.server, map_path(map_name), Some(session.persist));

    default()
}

#[derive(Parser)]
#[command(name = "restart", about = "Restart the current level")]
struct Restart;

/// Equivalent to `Host_Restart_f`: clients keep the spawn parms they had at the start of the
/// level, as `SetChangeParms` isn't run.
fn cmd_restart(In((caller, Restart)): In<(Entity, Restart)>, world: &mut World) -> ExecResult {
    if caller_server(world, caller).is_none() {
        return "`restart` must be run on a server".into();
    }

    // Like Quake, do nothing if there's no active level.
    let Some(map_path) = world.get_resource::<LevelState>().map(|level| level.map_path.clone())
    else {
        return default();
    };
    let Some(session) = world.remove_resource::<Session>() else {
        return default();
    };

    start_level(world, session.server, map_path, Some(session.persist));

    default()
}

/// Converts a map name given to a command (e.g. `e1m1`) into its asset path (`maps/e1m1.bsp`).
fn map_path(mut map_name: PathBuf) -> String {
    if map_name.extension().is_none() {
        map_name.set_extension("bsp");
    }

    // TODO: Asset paths always use `/`, should we handle this more robustly?
    format!("{}", PathBuf::from("maps").join(map_name).display())
}

/// Closes the current session and starts loading the level at `map_path` (e.g. `maps/e1m1.bsp`)
/// on `server`.
///
/// `persist` is the state to carry over from the previous level, or `None` for a fresh session.
/// Callers starting a fresh session should end the old one first with [`end_session`], so that
/// its clients are despawned.
pub(super) fn start_level(
    world: &mut World,
    server: Entity,
    map_path: String,
    persist: Option<SessionPersistent>,
) {
    // Immediately close the session for the previous level, to prevent clients from
    // receiving messages while the level load is in progress.
    world.remove_resource::<Session>();

    // See the `advance_pending_level` system.
    let asset_server = world.resource::<AssetServer>();
    let pending = PendingLevel {
        server,
        bsp: asset_server.load(&map_path),
        progs: asset_server.load("progs.dat"),
        map_name: map_path,
        worldspawn: None,
        persist,
        restore: None,
    };
    world.insert_resource(pending);

    // Messages from clients so far were sent during the previous level.
    world.resource_mut::<ClientMessageQueue>().clear();

    world.write_message(ServerEvent::LevelStarted { server });
}

use std::time::Duration;

use bevy::{
    ecs::{
        entity::Entity,
        system::{In, ResMut},
        world::EntityWorldMut,
    },
    log::warn,
};

use bevy_mod_commands::{CvarValue, RegisterCmdExt};

use super::clock::ServerClock;

/// Parses a cvar holding a length of time in seconds.
fn parse_seconds(value: &CvarValue) -> Option<Duration> {
    let secs: f32 = value.read().ok()?;
    Duration::try_from_secs_f32(secs).ok()
}

pub fn register_cvars(app: &mut EntityWorldMut) {
    app.cvar("temp1", "0", "Internal")
        .cvar("scratch1", "0", "Internal")
        .cvar("scratch2", "0", "Internal")
        .cvar("scratch3", "0", "Internal")
        .cvar("scratch4", "0", "Internal")
        .cvar("saved1", "0", "Internal")
        .cvar("saved2", "0", "Internal")
        .cvar("saved3", "0", "Internal")
        .cvar("saved4", "0", "Internal");

    app.cvar("sv_paused", "0", "1 if the server is paused, 0 otherwise")
        // TODO: Have a way to have cvars be basic getter/setter pairs so we can implement `deathmatch` and `coop`
        //       cvars in terms of this.
        .cvar("coop", "0", "1 for a co-op game, 0 otherwise")
        .cvar("deathmatch", "0", "Nonzero for a deathmatch game (2: weapons stay, items don't respawn)")
        .cvar(
            "teamplay",
            "0",
            "0: no teams, 1: friendly fire disabled, 2: friendly fire enabled",
        )
        .cvar("nomonsters", "0", "1 to inhibit monsters from spawning (in supported mods)")
        .cvar("noexit", "0", "1 to prevent players from leaving the level in deathmatch")
        .cvar("samelevel", "0", "1 to restart the same level instead of going to the next one")
        .cvar("skill", "1", "0: easy, 1: normal, 2: hard, 3: nightmare")
        .cvar("sv_gravity", "800", "Gravity strength")
        .cvar(
            "sv_stepheight",
            "18",
            "Max step size (for players and monsters)",
        )
        .cvar("fraglimit", "0", "End game when a player reaches this number of frags")
        .cvar("timelimit", "0", "End game when the level has been running for this amount of time (in seconds)")
        .cvar("sv_aim", "2", "Maximum auto-aim distance")
        .cvar("sv_maxvelocity", "2000", "Maximum velocity of entities")
        .cvar("sv_maxspeed", "320", "Set the ground speed that the player will try to walk at (not the maximum possible speed)")
        .cvar("sv_maxairspeed", "30", "Set the air speed that the player will try to move at (not the maximum possible speed)")
        .cvar("sv_stopspeed", "100", "Set the player's grounded friction")
        .cvar("sv_accelerate", "10", "Set the player's acceleration (on the ground and in the air)")
        .cvar("sv_friction", "4", "Set the player's air friction")
        .cvar("sv_seed", "0", "Seed for the server's random number generator, applied when a level starts")
        .cvar("sv_novis", "0", "1 to send every entity to every client, instead of only the ones they might be able to see")
        .cvar("sv_phs", "1", "1 to only send sounds to clients that might be able to hear them (attenuated sounds that aren't from brush entities), 0 to send every sound to every client")
        .cvar("sv_protocol", "666", "The network protocol for new levels: 15 (NetQuake), 666 (FitzQuake) or 999 (RMQ)")
        .cvar("sv_skipprotocol", "1", "1 to send messages to clients in the same process without encoding them, 0 to always encode them")
        .cvar("edgefriction", "2", "Friction multiplier when the player is about to walk off an edge")
        // TODO: This should be read-only, like in QSS and DarkPlaces.
        .cvar("pr_checkextension", "1", "1 if QuakeC can use checkextension to query engine extensions (read-only)")
        .cvar_on_set(
            "sv_mintic",
            "0.013888889",
            |In((_, value)): In<(Entity, CvarValue)>, mut clock: ResMut<ServerClock>| {
                match parse_seconds(&value) {
                    Some(tick) => clock.set_tick(tick),
                    None => warn!("Invalid sv_mintic {value:?}"),
                }
            },
            "Time between physics updates on the server, in seconds",
        )
        .cvar_on_set(
            "sys_ticrate",
            "0",
            |In((_, value)): In<(Entity, CvarValue)>, mut clock: ResMut<ServerClock>| {
                match parse_seconds(&value) {
                    Some(interval) => clock.set_snapshot_interval(interval),
                    None => warn!("Invalid sys_ticrate {value:?}"),
                }
            },
            "Time between updates sent to clients, in seconds (0 to send every physics update)",
        );
}

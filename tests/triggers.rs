//! Checks that walking into triggers runs them.
//!
//! The other slipgates (`e2m1` to `e4m1`, and `end`) need the registered data, so they aren't
//! tested here.
//!
//! Like `tests/parity.rs`, this needs the Quake data, so it is ignored by default:
//!
//! ```sh
//! SEISMON_QUAKE_DIR=/path/to/quake/id1 cargo test --test triggers -- --ignored
//! ```

mod common;

use bevy::{prelude::*, time::TimeUpdateStrategy};
use common::{MAX_LOAD_FRAMES, TestApp, build_app, quake_dir, string_cmd};
use seismon::{
    common::net::{ClientStat, ServerCmd, ServerMessage},
    server::{clock::DEFAULT_TICK, parity},
};

/// The player's edict.
const PLAYER: u16 = 1;

/// Runs `map start` and signs on a client.
fn start() -> TestApp {
    let mut app = build_app(quake_dir());
    load(&mut app, "start");
    app
}

/// Runs `map` and signs on a client, returning the commands the server sent while signing on.
fn load(app: &mut TestApp, map: &str) -> Vec<ServerCmd> {
    app.run_cmd(&format!("map {map}"));

    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "{map} didn't load");
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        if cursor.read(messages).next().is_some() {
            break;
        }
    }

    let mut sent = Vec::new();
    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(app, cmd);
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        sent.extend(cursor.read(messages).flat_map(|msg| msg.packet.to_vec()));
    }
    assert_eq!(parity::map_path(app.server_world()), Some(format!("maps/{map}.bsp").as_str()));

    let mut packet = &sent[..];
    std::iter::from_fn(|| ServerCmd::deserialize(&mut packet).unwrap()).collect()
}

/// Moves the player to the centre of brush model `model`, and returns the bytes sent to the
/// client over the next few ticks.
fn walk_into(app: &mut TestApp, model: &str) -> Vec<u8> {
    let (min, max) = parity::model_bounds(app.server_world(), model)
        .unwrap_or_else(|| panic!("start has no model {model}"));
    let centre = (min + max) / 2.;

    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    parity::move_edict(app.server_world_mut(), PLAYER, centre).unwrap();

    let mut sent = Vec::new();
    for _ in 0..5 {
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        sent.extend(cursor.read(messages).flat_map(|msg| msg.packet.to_vec()));
    }
    sent
}

fn changing_to(app: &TestApp) -> Option<&str> {
    parity::pending_map_path(app.server_world()).or(parity::map_path(app.server_world()))
}

/// Like `Host_Spawn_f`, signing on sends the level's monster and secret totals, which the client
/// shows on the scoreboard and intermission screen.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn e1m1_sign_on_sends_level_stats() {
    let mut app = build_app(quake_dir());
    let sent = load(&mut app, "e1m1");
    let stat = |stat: ClientStat| {
        sent.iter()
            .find_map(|cmd| match *cmd {
                ServerCmd::UpdateStat { stat: s, value } if s == stat => Some(value),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{stat:?} wasn't sent"))
    };
    assert!(stat(ClientStat::TotalMonsters) > 0);
    assert!(stat(ClientStat::TotalSecrets) > 0);
    assert_eq!(stat(ClientStat::KilledMonsters), 0);
    assert_eq!(stat(ClientStat::FoundSecrets), 0);
}

/// The "Walk into the Slipgate" message trigger, which straddles the root split of the area tree.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn start_root_linked_trigger() {
    let mut app = start();
    let sent = walk_into(&mut app, "*21");
    let needle = b"Slipgate";
    assert!(
        sent.windows(needle.len()).any(|window| window == needle),
        "the `*21` trigger_multiple didn't centerprint its message"
    );
}

/// The `e1m1` slipgate. This trigger is in a leaf of the area tree, but it (and every entity after
/// the first `\n` in the entity lump) used to be dropped by the map parser.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn start_e1m1_slipgate() {
    let mut app = start();
    walk_into(&mut app, "*14");
    assert_eq!(changing_to(&app), Some("maps/e1m1.bsp"));
}

/// QuakeC's `func_door` links doors into teams in `LinkDoors`, 0.1 seconds after it spawns. Until
/// then its `owner` is the world, and using it (as `door_use` does with `self.owner`) silently does
/// nothing. Quake runs the two frames before the player spawns 0.1 seconds long, so every door is
/// linked by the time the player can touch anything. LibreQuake's `lq_e3m1` relies on this: the
/// player starts in a `trigger_once` for the elevator they're standing in.
///
/// This uses the default tick rate, as the harness's longer ticks would hide the problem.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn e1m1_doors_linked_before_player_spawns() {
    let mut app = build_app(quake_dir());
    app.run_cmd("reset sv_mintic");
    app.server_world_mut().insert_resource(TimeUpdateStrategy::ManualDuration(DEFAULT_TICK));
    load(&mut app, "e1m1");

    let snapshot = parity::snapshot(app.server_world()).expect("e1m1 has no level");
    let field = |fields: &[(String, String)], name: &str| {
        fields.iter().find(|(field, _)| field == name).map(|(_, value)| value.clone())
    };
    let doors = snapshot
        .edicts
        .iter()
        .filter(|(_, fields)| field(fields, "classname").as_deref() == Some("\"door\""))
        .collect::<Vec<_>>();
    assert!(!doors.is_empty(), "e1m1 has no doors");
    for (edict, fields) in doors {
        // A door still waiting to link has no owner and a think due. Secret doors (which are
        // also called "door") never link, so they have neither.
        let unlinked = field(fields, "owner").as_deref() == Some("e0")
            && field(fields, "nextthink").as_deref() != Some("0.0");
        assert!(!unlinked, "door e{edict} wasn't linked before the player spawned");
    }
}

/// The trigger field which QuakeC's `LinkDoors` puts around the first double door in `e1m1` is
/// created and given its size some time after the level starts, so it has to be relinked by
/// `setsize` itself. This uses the default tick rate, as at longer ticks the field is relinked
/// anyway (by `force_retouch`, just after the player spawns).
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn e1m1_door_opens() {
    /// One of the two doors.
    const DOOR: u16 = 21;
    /// The centre of the doors' trigger field.
    const FIELD: Vec3 = Vec3::new(128., 1800., -144.);

    let mut app = build_app(quake_dir());
    // The harness slows the server down, so undo that before loading.
    app.run_cmd("reset sv_mintic");
    app.server_world_mut().insert_resource(TimeUpdateStrategy::ManualDuration(DEFAULT_TICK));
    load(&mut app, "e1m1");
    // Long enough for the doors to have been linked.
    for _ in 0..72 {
        app.update();
    }

    parity::move_edict(app.server_world_mut(), PLAYER, FIELD).unwrap();
    for _ in 0..36 {
        app.update();
    }

    let origin = parity::edict_origin(app.server_world_mut(), DOOR).unwrap();
    // A closed door is where the map put it, which for a brush entity is the origin. Something
    // else may have opened it already, which is just as good.
    assert_ne!(origin, Vec3::ZERO, "the door didn't open");
}

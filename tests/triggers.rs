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
//!
//! Tests of LibreQuake maps also need `SEISMON_LIBREQUAKE_DIR`, the path of LibreQuake's `id1`.

mod common;

use bevy::{prelude::*, time::TimeUpdateStrategy};
use common::{
    MAX_LOAD_FRAMES, MessageDecoder, TICK, TestApp, build_app, librequake_dir, logged_errors,
    quake_dir, send, string_cmd,
};
use seismon::{
    common::net::{ButtonFlags, ClientCmd, ClientStat, ServerCmd, ServerMessage},
    server::{clock::DEFAULT_TICK, parity},
};
use seismon_utils::QAngles;

/// The player's edict.
const PLAYER: u16 = 1;

/// Runs `map start` and signs on a client.
fn start() -> TestApp {
    logged_errors();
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

    let mut decoder = MessageDecoder::new(app);
    let mut sent = Vec::new();
    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(app, cmd);
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        sent.extend(decoder.decode(cursor.read(messages)));
    }
    assert_eq!(parity::map_path(app.server_world()), Some(format!("maps/{map}.bsp").as_str()));

    sent
}

/// Moves the player to the centre of brush model `model`, and returns the commands sent to the
/// client over the next few ticks.
fn walk_into(app: &mut TestApp, model: &str) -> Vec<ServerCmd> {
    let (min, max) = parity::model_bounds(app.server_world(), model)
        .unwrap_or_else(|| panic!("start has no model {model}"));
    let centre = (min + max) / 2.;

    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    parity::move_edict(app.server_world_mut(), PLAYER, centre).unwrap();

    let mut decoder = MessageDecoder::new(app);
    let mut sent = Vec::new();
    for _ in 0..5 {
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        sent.extend(decoder.decode(cursor.read(messages)));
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
        sent.iter().any(|cmd| matches!(
            cmd,
            ServerCmd::CenterPrint { text } if text.raw.windows(needle.len()).any(|w| w == needle)
        )),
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

/// The number of errors so far that say QuakeC was given an entity that isn't its own (e.g. one
/// from the previous level, or one that has been removed).
fn stale_entity_errors() -> usize {
    logged_errors().iter().filter(|e| e.contains("belongs to a different QuakeC VM")).count()
}

/// Waits for the level change to `map` to finish, signs on to the new level, and plays it for a
/// while.
fn sign_on_after_change(app: &mut TestApp, map: &str) {
    let path = format!("maps/{map}.bsp");
    assert_eq!(changing_to(app), Some(path.as_str()));

    // Wait for the new level to start talking to the client, as `load` does.
    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    cursor.read(app.server_world().resource::<Messages<ServerMessage>>()).for_each(drop);
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "{map} didn't load");
        app.update();
        let loaded = parity::map_path(app.server_world()) == Some(path.as_str());
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        if cursor.read(messages).count() > 0 && loaded {
            break;
        }
    }

    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(app, cmd);
        app.update();
    }
    assert!(
        parity::edict_origin(app.server_world_mut(), PLAYER).is_ok(),
        "the player didn't spawn in {map}"
    );

    for _ in 0..200 {
        app.update();
    }
}

/// Taking the `e1m1` slipgate changes level straight away. Signing on to the new level and playing
/// it must not hand QuakeC any entity that isn't its own.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn start_e1m1_changelevel_signs_on_cleanly() {
    let before = stale_entity_errors();

    let mut app = start();
    walk_into(&mut app, "*14");
    sign_on_after_change(&mut app, "e1m1");

    assert_eq!(stale_entity_errors(), before, "{:#?}", logged_errors());
}

/// The end of `e1m1` goes through the intermission first: the level only changes once the player
/// presses a button.
#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn e1m1_e1m2_changelevel_signs_on_cleanly() {
    logged_errors();
    let before = stale_entity_errors();

    let mut app = build_app(quake_dir());
    load(&mut app, "e1m1");
    for _ in 0..20 {
        app.update();
    }

    // `InitTrigger` clears the trigger's model, so go by its bounds.
    let snapshot = parity::snapshot(app.server_world()).expect("e1m1 has no level");
    let fields = snapshot
        .edicts
        .iter()
        .map(|(_, fields)| fields)
        .find(|fields| {
            fields
                .iter()
                .any(|(name, value)| name == "classname" && value == "\"trigger_changelevel\"")
        })
        .expect("e1m1 has no trigger_changelevel");
    let vector = |name: &str| {
        let (_, value) = fields.iter().find(|(field, _)| field == name).unwrap();
        let [x, y, z] = value
            .trim_matches(['[', ']'])
            .split(',')
            .map(|c| c.parse::<f32>().unwrap())
            .collect::<Vec<_>>()[..]
        else {
            panic!("{name} isn't a vector: {value}")
        };
        Vec3::new(x, y, z)
    };
    let centre = (vector("absmin") + vector("absmax")) / 2.;
    parity::move_edict(app.server_world_mut(), PLAYER, centre).unwrap();
    for _ in 0..5 {
        app.update();
    }

    // Press fire until the intermission ends.
    for tick in 0.. {
        assert!(tick < 1000, "the intermission didn't end");
        if changing_to(&app) == Some("maps/e1m2.bsp") {
            break;
        }
        send(
            &mut app,
            ClientCmd::Move {
                delta_time: TICK,
                angles: QAngles::default(),
                fwd_move: 0,
                side_move: 0,
                up_move: 0,
                button_flags: if tick % 2 == 0 {
                    ButtonFlags::ATTACK
                } else {
                    ButtonFlags::empty()
                },
                impulse: 0,
            },
        );
        app.update();
    }
    sign_on_after_change(&mut app, "e1m2");

    assert_eq!(stale_entity_errors(), before, "{:#?}", logged_errors());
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

/// The edicts whose field `name` is `value`, as `parity::snapshot` formats it.
fn edicts_where(app: &TestApp, name: &str, value: &str) -> Vec<u16> {
    let snapshot = parity::snapshot(app.server_world()).expect("there is no level");
    snapshot
        .edicts
        .iter()
        .filter(|(_, fields)| fields.iter().any(|(field, v)| field == name && v == value))
        .map(|&(edict, _)| edict)
        .collect()
}

/// Walks the player into the front of `func_button` brush model `model`, which is pressed towards
/// `yaw`, from just outside it.
fn press_button(app: &mut TestApp, model: &str, yaw: f32) {
    /// How far the player starts from the button, beyond touching it.
    const GAP: f32 = 8.;
    /// The player's half-width.
    const HALF_WIDTH: f32 = 16.;

    let (min, max) = parity::model_bounds(app.server_world(), model)
        .unwrap_or_else(|| panic!("there is no model {model}"));
    let centre = (min + max) / 2.;
    let forward = Vec2::from_angle(yaw.to_radians());
    let half_depth = ((max - min).truncate() / 2.).dot(forward.abs());
    let start = centre.truncate() - forward * (half_depth + HALF_WIDTH + GAP);
    parity::move_edict(app.server_world_mut(), PLAYER, start.extend(centre.z)).unwrap();

    for _ in 0..10 {
        send(
            app,
            ClientCmd::Move {
                delta_time: TICK,
                angles: QAngles { pitch_deg: 0., yaw_deg: yaw, roll_deg: 0. },
                fwd_move: 200,
                side_move: 0,
                up_move: 0,
                button_flags: ButtonFlags::empty(),
                impulse: 0,
            },
        );
        app.update();
    }
}

/// `lq_e1m1`'s three-button door is blocked by two invisible doors, which a `trigger_relay` that it
/// shares a targetname with removes with `killtarget`. `SUB_UseTargets` removes each one it finds
/// before it calls `find` again from it, so `find` has to carry on from a removed entity.
#[test]
#[ignore = "needs the LibreQuake data, see the module docs"]
fn lq_e1m1_killtarget_removes_every_match() {
    const BLOCKERS: &str = "\"three_button_door_backside\"";

    let mut app = build_app(librequake_dir());
    load(&mut app, "lq_e1m1");
    // Long enough for the doors to have been linked.
    for _ in 0..20 {
        app.update();
    }
    assert_eq!(edicts_where(&app, "targetname", BLOCKERS).len(), 2);

    for (model, yaw) in [("*4", -90.), ("*5", -90.), ("*6", 90.)] {
        press_button(&mut app, model, yaw);
    }

    for model in ["*4", "*5", "*6"] {
        let [button] = edicts_where(&app, "model", &format!("\"{model}\""))[..] else {
            panic!("there is no button {model}");
        };
        let origin = parity::edict_origin(app.server_world_mut(), button).unwrap();
        assert_ne!(origin, Vec3::ZERO, "button {model} wasn't pressed");
    }
    assert_eq!(
        edicts_where(&app, "targetname", BLOCKERS),
        [0u16; 0],
        "the blockers weren't all removed"
    );
}

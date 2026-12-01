//! Checks that the server only sends clients the entities in their PVS, like Quake's
//! `SV_WriteEntitiesToClient`.
//!
//! Like `tests/parity.rs`, this needs the Quake data, so it is ignored by default:
//!
//! ```sh
//! SEISMON_QUAKE_DIR=/path/to/quake/id1 cargo test --test vis -- --ignored
//! ```

mod common;

use std::{collections::BTreeSet, io::BufReader};

use bevy::prelude::*;
use common::{MAX_LOAD_FRAMES, TICK, TestApp, build_app, quake_dir, send, string_cmd};
use seismon::common::net::{ButtonFlags, ClientCmd, ServerCmd, ServerMessage};
use seismon_utils::QAngles;

/// The edict of the only client.
const PLAYER: u16 = 1;

/// The entities sent to the client by one snapshot.
#[derive(Debug, Default)]
struct Sent {
    baselines: BTreeSet<u16>,
    updates: BTreeSet<u16>,
}

fn decode(packets: &[Vec<u8>], sent: &mut Sent) {
    for packet in packets {
        let mut reader = BufReader::new(packet.as_slice());
        loop {
            match ServerCmd::deserialize(&mut reader) {
                Ok(Some(ServerCmd::SpawnBaseline { ent_id, .. })) => {
                    sent.baselines.insert(ent_id);
                }
                Ok(Some(ServerCmd::FastUpdate(update))) => {
                    sent.updates.insert(update.ent_id);
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => panic!("Failed parsing a server message: {e}"),
            }
        }
    }
}

/// Signs a client on to `map` (after running `cvars`), standing still for `ticks` ticks, and
/// returns everything it was sent since spawning, plus the updates of the last snapshot.
fn run(map: &str, cvars: &[&str], ticks: usize) -> (Sent, BTreeSet<u16>) {
    let mut app = build_app(quake_dir());
    for cmd in cvars {
        app.run_cmd(cmd);
        app.update();
    }
    app.run_cmd(&format!("map {map}"));

    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    let mut take_messages = |app: &mut TestApp| -> Vec<Vec<u8>> {
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        cursor.read(messages).map(|msg| msg.packet.to_vec()).collect()
    };

    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "{map} didn't load");
        app.update();
        if !take_messages(&mut app).is_empty() {
            break;
        }
    }

    let mut sent = Sent::default();
    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(&mut app, cmd);
        app.update();
        decode(&take_messages(&mut app), &mut sent);
    }

    let mut last = Sent::default();
    for _ in 0..ticks {
        send(
            &mut app,
            ClientCmd::Move {
                delta_time: TICK,
                angles: QAngles::default(),
                fwd_move: 0,
                side_move: 0,
                up_move: 0,
                button_flags: ButtonFlags::empty(),
                impulse: 0,
            },
        );
        app.update();
        let messages = take_messages(&mut app);
        if messages.is_empty() {
            continue;
        }

        last = Sent::default();
        decode(&messages, &mut last);
        sent.baselines.extend(&last.baselines);
        sent.updates.extend(&last.updates);
    }

    (sent, last.updates)
}

#[test]
#[ignore = "needs the Quake data (set SEISMON_QUAKE_DIR)"]
fn only_entities_in_the_pvs_are_sent() {
    const TICKS: usize = 10;

    let (culled, culled_last) = run("e1m1", &[], TICKS);
    let (all, all_last) = run("e1m1", &["sv_novis 1"], TICKS);

    eprintln!(
        "{} baselines, {} entities sent without culling, {} with",
        all.baselines.len(),
        all_last.len(),
        culled_last.len()
    );

    // Culling doesn't change which entities the client knows about.
    assert_eq!(culled.baselines, all.baselines);

    // The client's own entity is always sent.
    assert!(culled_last.contains(&PLAYER), "The player wasn't sent: {culled_last:?}");
    assert!(all_last.contains(&PLAYER));

    // Without culling, every entity with a baseline is sent each snapshot.
    let networked = all.baselines.iter().filter(|&&ent| ent != 0).copied().collect();
    assert_eq!(all_last, networked);

    // With it, only some are: the start of e1m1 can't see most of the level.
    assert!(culled_last.is_subset(&all_last));
    assert!(
        culled_last.len() * 2 < all_last.len(),
        "Expected most entities to be culled, but {} of {} were sent",
        culled_last.len(),
        all_last.len(),
    );
}

//! Saving and loading games.
//!
//! This needs the Quake data, so it is ignored by default:
//!
//! ```sh
//! SEISMON_QUAKE_DIR=/path/to/quake/id1 cargo test --test save -- --ignored
//! ```

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use seismon::{
    common::net::{ButtonFlags, ClientCmd, ServerCmd, ServerMessage},
    server::parity,
};
use seismon_utils::QAngles;

mod common;

use common::{MAX_LOAD_FRAMES, TICK, TestApp, build_app_with_dirs, quake_dir, send, string_cmd};

fn run_cmd(app: &mut TestApp, cmd: &str) {
    app.run_cmd(cmd);
}

/// Runs frames until a level starts loading, and then until the server sends its sign-on data.
fn wait_for_level(app: &mut TestApp, what: &str) {
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "{what} didn't start loading");
        if parity::pending_map_path(app.server_world()).is_some() {
            break;
        }
        app.update();
    }

    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    cursor.read(app.server_world().resource::<Messages<ServerMessage>>()).for_each(drop);
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "{what} didn't load");
        app.update();
        let messages = app.server_world().resource::<Messages<ServerMessage>>();
        if cursor.read(messages).next().is_some() {
            return;
        }
    }
}

fn walk(app: &mut TestApp, ticks: usize, yaw_deg: f32) {
    for tick in 0..ticks {
        send(
            app,
            ClientCmd::Move {
                delta_time: TICK,
                angles: QAngles { pitch_deg: 0., yaw_deg, roll_deg: 0. },
                fwd_move: 200,
                side_move: 0,
                up_move: 0,
                button_flags: if tick % 20 == 0 {
                    ButtonFlags::ATTACK
                } else {
                    ButtonFlags::empty()
                },
                impulse: 0,
            },
        );
        app.update();
    }
}

/// The snapshot of the level, without the RNG state (which isn't saved).
fn snapshot(app: &TestApp) -> String {
    let mut snapshot = parity::snapshot(app.server_world()).expect("No level is loaded");
    snapshot.edicts.retain(|(edict, _)| *edict != u16::MAX);
    snapshot.to_text()
}

/// The first line that differs between two snapshots, for a readable failure.
fn first_difference(a: &str, b: &str) -> Option<(String, String)> {
    let (a, b) = (a.lines().collect::<Vec<_>>(), b.lines().collect::<Vec<_>>());
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(""), b.get(i).copied().unwrap_or(""));
        if x != y {
            let fields = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
            let (fx, fy) = (fields(x), fields(y));
            let diff = fx
                .iter()
                .zip(&fy)
                .filter(|(x, y)| x != y)
                .map(|(x, y)| format!("{x} -> {y}"))
                .collect::<Vec<_>>();
            return Some((
                format!("line {i}: {}", fx.first().map_or("", |s| s.as_str())),
                diff.join(", "),
            ));
        }
    }
    None
}

#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn save_and_load_restores_the_level() {
    // SAFETY: This is the only test in this binary, and no other threads read the environment yet.
    unsafe { std::env::set_var("SEISMON_PARITY_ALL_FIELDS", "1") };

    let save_dir: PathBuf =
        std::env::temp_dir().join(format!("seismon-save-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&save_dir);
    std::fs::create_dir_all(&save_dir).unwrap();

    let mut app = build_app_with_dirs([quake_dir(), save_dir.clone()]);
    run_cmd(&mut app, "map e1m1");
    wait_for_level(&mut app, "e1m1");
    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(&mut app, cmd);
        app.update();
    }

    // Face away from the spawn direction, so the restored view direction can be checked.
    walk(&mut app, 60, 135.);

    // Pause, so that the snapshot is of exactly the saved state.
    run_cmd(&mut app, "sv_paused 1");
    app.update();
    // Capture the game, then write it, as the client's save screen does.
    run_cmd(&mut app, "sv_save");
    app.update();
    run_cmd(&mut app, "sv_save --pending test");
    let save_path = save_dir.join("saves/test.sav");
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "The save wasn't written");
        app.update();
        if save_path.exists() && std::fs::metadata(&save_path).unwrap().len() > 0 {
            break;
        }
    }
    // Let the writer finish.
    for _ in 0..10 {
        app.update();
    }
    let saved = snapshot(&app);
    let saved_angles = parity::edict_angles(app.server_world(), 1);
    let size = std::fs::metadata(&save_path).unwrap().len();
    assert!(size < 512 * 1024, "The save is unexpectedly large ({size} bytes)");

    // Change the level, and then load the save.
    run_cmd(&mut app, "sv_paused 0");
    app.update();
    walk(&mut app, 40, 90.);
    assert_ne!(snapshot(&app), saved, "The level should have changed since saving");

    run_cmd(&mut app, "sv_paused 1");
    run_cmd(&mut app, "sv_load test");
    wait_for_level(&mut app, "The save");
    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    for cmd in ["prespawn", "spawn", "begin"] {
        string_cmd(&mut app, cmd);
        app.update();
    }
    let loaded = snapshot(&app);

    // The client resets its view angles for each level, so the server has to tell it where the
    // saved player was looking.
    let set_angles = cursor
        .read(app.server_world().resource::<Messages<ServerMessage>>())
        .flat_map(|msg| {
            let mut packet = &msg.packet[..];
            std::iter::from_fn(move || ServerCmd::deserialize(&mut packet).ok().flatten())
                .collect::<Vec<_>>()
        })
        .filter_map(|cmd| match cmd {
            ServerCmd::SetAngle { angles } => Some(angles),
            _ => None,
        })
        .collect::<Vec<_>>();
    let saved_angles = saved_angles.expect("The player should exist");
    let [angles] = set_angles[..] else {
        panic!("Expected one `SetAngle` on sign-on, got {set_angles:?}");
    };
    assert_eq!(
        (angles.pitch_deg, angles.yaw_deg, angles.roll_deg),
        (saved_angles.x, saved_angles.y, 0.),
        "The client should look where the saved player was looking"
    );

    if let Some((line, diff)) = first_difference(&saved, &loaded) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/save");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("saved.txt"), &saved).unwrap();
        std::fs::write(dir.join("loaded.txt"), &loaded).unwrap();
        panic!(
            "The loaded level differs from the saved one at {line}: {diff} (see {})",
            dir.display()
        );
    }

    // The game carries on from the save.
    run_cmd(&mut app, "sv_paused 0");
    app.update();
    walk(&mut app, 20, 0.);
    assert_ne!(snapshot(&app), loaded, "The game should run after loading");

    let _ = std::fs::remove_dir_all(&save_dir);
}

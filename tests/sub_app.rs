//! Checks a server running in a world of its own (a sub-app, or on its own thread), driven only
//! through its host's world, as the listen server's client does with `--listen-server sub-app` or
//! `--listen-server thread`.
//!
//! This needs the Quake data, so it is ignored by default:
//!
//! ```sh
//! SEISMON_QUAKE_DIR=/path/to/quake/id1 cargo test --test sub_app -- --ignored
//! ```

// Not every helper is used here.
#[allow(dead_code)]
mod common;

use std::{io::BufReader, sync::Arc, time::Duration};

use bevy::prelude::*;
use bevy_mod_commands::Cmd;
use bevy_trenchbroom::bsp::Bsp;
use common::{MAX_LOAD_FRAMES, ServerMode, TestApp, build_app_in, quake_dir};
use seismon::{
    common::{
        net::{ClientCmd, ClientMessage, MessageKind, ServerCmd, ServerMessage, SignOnStage},
        shared_asset::Shared,
    },
    server::{Client, HostRequest, ServerEvent, Session, parity},
};

#[test]
#[ignore = "needs the Quake data in SEISMON_QUAKE_DIR"]
fn host_starts_level_in_sub_app() {
    host_starts_level(ServerMode::SubApp);
}

#[test]
#[ignore = "needs the Quake data in SEISMON_QUAKE_DIR"]
fn host_starts_level_on_server_thread() {
    host_starts_level(ServerMode::Thread);
}

/// Updates the host. A threaded server runs in real time, so give it a moment.
fn update(app: &mut TestApp) {
    app.update();
    if app.mode == ServerMode::Thread {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Sign-on stages that the server sent in `packets`.
fn sign_on_stages(packets: &[u8]) -> Vec<SignOnStage> {
    let mut reader = BufReader::new(packets);
    let mut stages = Vec::new();
    while let Ok(Some(cmd)) = ServerCmd::deserialize(&mut reader) {
        if let ServerCmd::SignOnStage { stage } = cmd {
            stages.push(stage);
        }
    }
    stages
}

/// Starts a level through the host's world, and checks what the host and server see. The server's
/// world is only checked if the test can access it.
fn host_starts_level(mode: ServerMode) {
    let mut app = build_app_in(mode, [quake_dir()]);
    let in_sub_app = mode == ServerMode::SubApp;
    let server = app.server;
    // The host's own name for itself in requests. The server only passes it back.
    let host = app.world_mut().spawn_empty().id();

    app.world_mut().write_message(HostRequest::RunCmd {
        server,
        host,
        cmd: Cmd::parse("map start").unwrap().into_owned(),
    });

    let mut events = app.world().resource::<Messages<ServerEvent>>().get_cursor();
    let mut server_messages = app.world().resource::<Messages<ServerMessage>>().get_cursor();
    let mut bsp_events = app.world().resource::<Messages<AssetEvent<Bsp>>>().get_cursor();
    let (mut started, mut handled, mut sent) = (false, false, Vec::new());
    let (mut bsp_loads, mut shared_checked) = (0, false);
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "start didn't load");
        update(&mut app);

        bsp_loads += bsp_events
            .read(app.world().resource::<Messages<AssetEvent<Bsp>>>())
            .filter(|event| matches!(event, AssetEvent::Added { .. }))
            .count();

        // The server only holds the map while it builds the level, which keeps the host's copy
        // alive (nothing else holds it in this test), so compare them while it does.
        if in_sub_app
            && let Some((_, shared)) =
                app.server_world().resource::<Assets<Shared<Bsp>>>().iter().next()
        {
            let host_bsps = app.world().resource::<Assets<Bsp>>();
            let host_bsp = host_bsps.get(shared.source()).expect("`Shared` keeps the source alive");
            assert!(Arc::ptr_eq(&host_bsp.data, &shared.data));
            shared_checked = true;
        }

        for event in events.read(app.world().resource::<Messages<ServerEvent>>()) {
            match event {
                ServerEvent::LevelStarted { server: s } => {
                    assert_eq!(*s, server);
                    started = true;
                }
                ServerEvent::Handled { server: s, host: h, count } => {
                    assert_eq!((*s, *h, *count), (server, host, 1));
                    handled = true;
                }
                _ => {}
            }
        }
        let messages = app.world().resource::<Messages<ServerMessage>>();
        sent.extend(server_messages.read(messages).flat_map(|msg| msg.packet.to_vec()));

        if started && handled && !sent.is_empty() {
            break;
        }
    }

    // The server state is in the server's world, not the host's.
    assert!(!app.world().contains_resource::<Session>());
    if in_sub_app {
        assert_eq!(parity::map_path(app.server_world()), Some("maps/start.bsp"));
    }

    // The sign-on data reached the host's world.
    let mut reader = BufReader::new(sent.as_slice());
    let title = loop {
        match ServerCmd::deserialize(&mut reader) {
            Ok(Some(ServerCmd::ServerInfo { message, .. })) => break message.raw.into_owned(),
            Ok(Some(_)) => {}
            Ok(None) => panic!("the server didn't send ServerInfo"),
            Err(e) => panic!("failed parsing the sign-on data: {e}"),
        }
    };
    assert_eq!(title, b"Introduction");

    // The map was loaded once, by the host, and the server used the host's data.
    assert_eq!(bsp_loads, 1);
    assert!(shared_checked || !in_sub_app, "the server never had the shared map");

    // Client messages written in the host's world reach the server, even between ticks.
    let mut packet = Vec::new();
    ClientCmd::StringCmd { cmd: "prespawn".into() }.serialize(&mut packet).unwrap();
    app.world_mut().write_message(ClientMessage {
        client_id: 0,
        packet: packet.into(),
        kind: MessageKind::Reliable,
    });
    let mut reply = Vec::new();
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "the server didn't reply to `prespawn`");
        update(&mut app);
        let messages = app.world().resource::<Messages<ServerMessage>>();
        reply.extend(server_messages.read(messages).flat_map(|msg| msg.packet.to_vec()));
        if sign_on_stages(&reply).contains(&SignOnStage::ClientInfo) {
            break;
        }
    }

    if in_sub_app {
        let world = app.server_world_mut();
        assert_eq!(world.query::<&Client>().iter(world).count(), 1);
    }
}

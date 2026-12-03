//! Tests of the NetQuake-family codecs.
//!
//! The protocol 15 golden bytes were captured from the codec before protocols became pluggable,
//! and must stay byte-identical.

use std::time::Duration;

use bevy_math::Vec3;
use seismon_net::*;
use seismon_utils::QString;

use crate::*;

const ORIGIN: Vec3 = Vec3::new(1., -2., 3.5);

fn player_data_full() -> PlayerData {
    PlayerData {
        on_ground: true,
        in_water: true,
        view_height: Some(22.0),
        ideal_pitch: Some(-5.0),
        punch_pitch: Some(2.0),
        velocity_x: Some(320.0),
        punch_yaw: Some(-1.0),
        velocity_y: Some(-160.0),
        punch_roll: Some(1.0),
        velocity_z: Some(48.0),
        items: ItemFlags::SHOTGUN | ItemFlags::SHELLS,
        weapon_frame: Some(3),
        armor: Some(150),
        weapon_model_id: Some(42),
        health: 100,
        ammo: 25,
        ammo_shells: 25,
        ammo_nails: 50,
        ammo_rockets: 5,
        ammo_cells: 10,
        active_weapon: 1,
        weapon_alpha: DEFAULT_ALPHA,
    }
}

fn player_data_min() -> PlayerData {
    PlayerData {
        on_ground: false,
        in_water: false,
        view_height: None,
        ideal_pitch: None,
        punch_pitch: None,
        velocity_x: None,
        punch_yaw: None,
        velocity_y: None,
        punch_roll: None,
        velocity_z: None,
        items: ItemFlags::empty(),
        weapon_frame: None,
        armor: None,
        weapon_model_id: None,
        health: -20,
        ammo: 0,
        ammo_shells: 0,
        ammo_nails: 0,
        ammo_rockets: 0,
        ammo_cells: 0,
        active_weapon: 0,
        weapon_alpha: DEFAULT_ALPHA,
    }
}

fn client_move() -> ClientCmd {
    ClientCmd::Move {
        delta_time: Duration::from_millis(1234),
        angles: [90.0, -90.0, 10.0].into(),
        fwd_move: 200,
        side_move: -350,
        up_move: 0,
        button_flags: ButtonFlags::ATTACK | ButtonFlags::JUMP,
        impulse: 10,
    }
}

/// One of every server command, with its encoding under protocol 15.
fn golden_server() -> Vec<(&'static str, ServerCmd, &'static [u8])> {
    let origin = ORIGIN;
    vec![
        ("bad", ServerCmd::Bad, &[0]),
        ("nop", ServerCmd::NoOp, &[1]),
        ("disconnect", ServerCmd::Disconnect, &[2]),
        (
            "update_stat",
            ServerCmd::UpdateStat { stat: ClientStat::Nails, value: 64 },
            &[3, 7, 64, 0, 0, 0],
        ),
        ("version", ServerCmd::Version { version: 15 }, &[4, 15, 0, 0, 0]),
        ("set_view", ServerCmd::SetView { ent_id: 300 }, &[5, 44, 1]),
        (
            "sound_full",
            ServerCmd::Sound {
                volume: Some(200),
                attenuation: Some(0.5),
                entity_id: 17,
                channel: 3,
                sound_id: 9,
                position: origin,
            },
            &[6, 3, 200, 32, 139, 0, 9, 8, 0, 240, 255, 28, 0],
        ),
        (
            "sound_min",
            ServerCmd::Sound {
                volume: None,
                attenuation: None,
                entity_id: 4000,
                channel: 7,
                sound_id: 255,
                position: -origin,
            },
            &[6, 0, 7, 125, 255, 248, 255, 16, 0, 228, 255],
        ),
        ("time", ServerCmd::Time { time: 23.07 }, &[7, 92, 143, 184, 65]),
        (
            "print",
            ServerCmd::Print { text: QString::from("print test") },
            &[8, 112, 114, 105, 110, 116, 32, 116, 101, 115, 116, 0],
        ),
        ("stuff_text", ServerCmd::StuffText { text: QString::from("bf\n") }, &[9, 98, 102, 10, 0]),
        (
            "set_angle",
            ServerCmd::SetAngle { angles: [90.0, -90.0, 45.0].into() },
            &[10, 64, 192, 32],
        ),
        (
            "server_info",
            ServerCmd::ServerInfo {
                max_clients: 8,
                game_type: GameType::Deathmatch,
                message: QString::from("Test"),
                model_precache: vec!["maps/e1m1.bsp".into(), "*1".into()],
                sound_precache: vec!["a.wav".into()],
            },
            &[
                11, 15, 0, 0, 0, 8, 1, 84, 101, 115, 116, 0, 109, 97, 112, 115, 47, 101, 49, 109,
                49, 46, 98, 115, 112, 0, 42, 49, 0, 0, 97, 46, 119, 97, 118, 0, 0,
            ],
        ),
        (
            "light_style",
            ServerCmd::LightStyle { id: 11, value: QString::from("aazz") },
            &[12, 11, 97, 97, 122, 122, 0],
        ),
        (
            "update_name",
            ServerCmd::UpdateName { player_id: 7, new_name: QString::from("player") },
            &[13, 7, 112, 108, 97, 121, 101, 114, 0],
        ),
        (
            "update_frags",
            ServerCmd::UpdateFrags { player_id: 7, new_frags: -3 },
            &[14, 7, 253, 255],
        ),
        (
            "player_data_full",
            ServerCmd::PlayerData(player_data_full()),
            &[
                15, 255, 126, 22, 251, 2, 20, 255, 246, 1, 3, 1, 1, 0, 0, 3, 150, 42, 100, 0, 25,
                25, 50, 5, 10, 1,
            ],
        ),
        (
            "player_data_min",
            ServerCmd::PlayerData(player_data_min()),
            &[15, 0, 2, 0, 0, 0, 0, 236, 255, 0, 0, 0, 0, 0, 0],
        ),
        ("stop_sound", ServerCmd::StopSound { entity_id: 17, channel: 3 }, &[16, 139, 0]),
        (
            "update_colors",
            ServerCmd::UpdateColors { player_id: 11, new_colors: PlayerColor::new(4, 13) },
            &[17, 11, 77],
        ),
        (
            "particle",
            ServerCmd::Particle {
                origin,
                direction: Vec3::new(1.0, -0.5, 0.25),
                count: 20,
                color: 73,
            },
            &[18, 8, 0, 240, 255, 28, 0, 16, 248, 4, 20, 73],
        ),
        (
            "damage",
            ServerCmd::Damage { armor: 5, blood: 10, source: origin },
            &[19, 5, 10, 8, 0, 240, 255, 28, 0],
        ),
        (
            "spawn_static",
            ServerCmd::SpawnStatic {
                state: EntityState {
                    model_id: 12,
                    frame_id: 2,
                    colormap: 0,
                    skin_id: 1,
                    origin,
                    angles: Vec3::new(0., 90., 0.),
                    ..EntityState::uninitialized()
                },
            },
            &[20, 12, 2, 0, 1, 8, 0, 0, 240, 255, 64, 28, 0, 0],
        ),
        (
            "spawn_baseline",
            ServerCmd::SpawnBaseline {
                ent_id: 300,
                state: EntityState {
                    model_id: 3,
                    frame_id: 4,
                    colormap: 1,
                    skin_id: 2,
                    origin,
                    angles: Vec3::new(45., 180., 0.),
                    ..EntityState::uninitialized()
                },
            },
            &[22, 44, 1, 3, 4, 1, 2, 8, 0, 32, 240, 255, 128, 28, 0, 0],
        ),
        (
            "temp_entity_point",
            ServerCmd::TempEntity {
                temp_entity: TempEntity::Point { kind: PointEntityKind::Explosion, origin },
            },
            &[23, 3, 8, 0, 240, 255, 28, 0],
        ),
        (
            "temp_entity_color",
            ServerCmd::TempEntity {
                temp_entity: TempEntity::Point {
                    kind: PointEntityKind::ColorExplosion { color_start: 10, color_len: 4 },
                    origin,
                },
            },
            &[23, 12, 8, 0, 240, 255, 28, 0, 10, 4],
        ),
        (
            "temp_entity_beam",
            ServerCmd::TempEntity {
                temp_entity: TempEntity::Beam {
                    kind: BeamEntityKind::Lightning { model_id: 2 },
                    entity_id: 7,
                    start: origin,
                    end: -origin,
                },
            },
            &[23, 6, 7, 0, 8, 0, 240, 255, 28, 0, 248, 255, 16, 0, 228, 255],
        ),
        (
            "temp_entity_grapple",
            ServerCmd::TempEntity {
                temp_entity: TempEntity::Beam {
                    kind: BeamEntityKind::Grapple,
                    entity_id: 3,
                    start: origin,
                    end: origin,
                },
            },
            &[23, 13, 3, 0, 8, 0, 240, 255, 28, 0, 8, 0, 240, 255, 28, 0],
        ),
        ("set_pause", ServerCmd::SetPause { paused: true }, &[24, 1]),
        ("sign_on_stage", ServerCmd::SignOnStage { stage: SignOnStage::Begin }, &[25, 3]),
        (
            "center_print",
            ServerCmd::CenterPrint { text: QString::from("center") },
            &[26, 99, 101, 110, 116, 101, 114, 0],
        ),
        ("killed_monster", ServerCmd::KilledMonster, &[27]),
        ("found_secret", ServerCmd::FoundSecret, &[28]),
        (
            "static_sound",
            ServerCmd::StaticSound { origin, sound_id: 9, volume: 255, attenuation: 64 },
            &[29, 8, 0, 240, 255, 28, 0, 9, 255, 64],
        ),
        ("intermission", ServerCmd::Intermission, &[30]),
        (
            "finale",
            ServerCmd::Finale { text: QString::from("finale") },
            &[31, 102, 105, 110, 97, 108, 101, 0],
        ),
        ("cd_track", ServerCmd::CdTrack { track: 5, loop_: 1 }, &[32, 5, 1]),
        ("sell_screen", ServerCmd::SellScreen, &[33]),
        (
            "cutscene",
            ServerCmd::Cutscene { text: QString::from("cutscene") },
            &[34, 99, 117, 116, 115, 99, 101, 110, 101, 0],
        ),
        (
            "update_short",
            ServerCmd::FastUpdate(EntityUpdate {
                frame_id: Some(6),
                origin_x: Some(100.0),
                yaw: Some(90.0),
                ..EntityUpdate::empty(5)
            }),
            &[210, 5, 6, 32, 3, 64],
        ),
        (
            "update_full",
            ServerCmd::FastUpdate(EntityUpdate {
                model_id: Some(30),
                frame_id: Some(6),
                colormap: Some(1),
                skin_id: Some(2),
                effects: Some(EntityEffects::MUZZLE_FLASH),
                origin_x: Some(100.0),
                pitch: Some(10.0),
                origin_y: Some(-50.5),
                yaw: Some(90.0),
                origin_z: Some(24.0),
                roll: Some(5.0),
                no_lerp: true,
                ..EntityUpdate::empty(600)
            }),
            &[255, 127, 88, 2, 30, 6, 1, 2, 2, 32, 3, 7, 108, 254, 64, 192, 0, 3],
        ),
        ("update_empty", ServerCmd::FastUpdate(EntityUpdate::empty(9)), &[128, 9]),
    ]
}

/// One of every client command, with its encoding under protocol 15.
fn golden_client() -> Vec<(&'static str, ClientCmd, &'static [u8])> {
    vec![
        ("clc_nop", ClientCmd::NoOp, &[1]),
        ("clc_disconnect", ClientCmd::Disconnect, &[2]),
        (
            "clc_move",
            client_move(),
            &[3, 0, 64, 154, 68, 64, 192, 7, 200, 0, 162, 254, 0, 0, 5, 10],
        ),
        (
            "clc_string",
            ClientCmd::StringCmd { cmd: "prespawn".into() },
            &[4, 112, 114, 101, 115, 112, 97, 119, 110, 0],
        ),
    ]
}

fn encode(protocol: &dyn NetProtocol, cmd: &ServerCmd) -> Vec<u8> {
    let mut out = Vec::new();
    protocol.encode_server_cmd(cmd, &mut out).unwrap();
    out
}

fn encode_client(protocol: &dyn NetProtocol, cmd: &ClientCmd) -> Vec<u8> {
    let mut out = Vec::new();
    protocol.encode_client_cmd(cmd, &mut out).unwrap();
    out
}

fn decode_one(protocol: &'static dyn NetProtocol, bytes: &[u8]) -> ServerCmd {
    let mut reader = bytes;
    let cmd = ServerCmdDecoder::new(protocol).decode(&mut reader).unwrap().unwrap();
    assert!(reader.is_empty(), "{} trailing bytes after {cmd:?}", reader.len());
    cmd
}

fn decode_client_one(protocol: &dyn NetProtocol, bytes: &[u8]) -> ClientCmd {
    let mut reader = bytes;
    let cmd = protocol.decode_client_cmd(&mut reader).unwrap().unwrap();
    assert!(reader.is_empty(), "{} trailing bytes after {cmd:?}", reader.len());
    cmd
}

#[test]
fn netquake_server_golden() {
    for (name, cmd, bytes) in golden_server() {
        assert_eq!(encode(&NETQUAKE, &cmd), bytes, "encoding {name}");
        // Decoding may lose precision (see `netquake_lossless_round_trips`), but must consume
        // exactly the encoded bytes.
        decode_one(&NETQUAKE, bytes);
    }
}

#[test]
fn netquake_client_golden() {
    for (name, cmd, bytes) in golden_client() {
        assert_eq!(encode_client(&NETQUAKE, &cmd), bytes, "encoding {name}");
        decode_client_one(&NETQUAKE, bytes);
    }
}

#[test]
fn netquake_lossless_round_trips() {
    // Values that survive quantisation exactly.
    for name in ["update_stat", "set_view", "sound_full", "sound_min", "server_info", "particle"] {
        let (_, cmd, bytes) = golden_server().into_iter().find(|(n, ..)| *n == name).unwrap();
        assert_eq!(decode_one(&NETQUAKE, bytes), cmd, "{name}");
    }
}

#[test]
fn fitzquake_is_netquake_superset() {
    for (name, cmd, bytes) in golden_server() {
        let encoded = encode(&FITZQUAKE, &cmd);
        if name == "server_info" {
            // Only the version differs.
            assert_eq!(&encoded[1..5], 666i32.to_le_bytes());
            assert_eq!(encoded[5..], bytes[5..]);
        } else {
            assert_eq!(encoded, bytes, "{name}");
        }
        decode_one(&FITZQUAKE, &encoded);
    }

    for (name, cmd, bytes) in golden_client() {
        if name != "clc_move" {
            assert_eq!(encode_client(&FITZQUAKE, &cmd), bytes, "{name}");
        }
    }
}

#[test]
fn fitzquake_extended_update() {
    let update = EntityUpdate { model_id: Some(300), alpha: Some(0.5), ..EntityUpdate::empty(5) };
    let cmd = ServerCmd::FastUpdate(update.clone());
    // MOREBITS | MODEL | EXTEND1 | ALPHA | MODEL2
    let bytes = [0x81, 0x84, 0x05, 5, 44, 128, 1];
    assert_eq!(encode(&FITZQUAKE, &cmd), bytes);

    let ServerCmd::FastUpdate(decoded) = decode_one(&FITZQUAKE, &bytes) else { panic!() };
    assert_eq!(decoded.model_id, Some(300));
    assert_eq!(decoded.alpha, Some(127.0 / 254.0));

    // NetQuake can't send large models: QuakeSpasm doesn't send the entity at all.
    let mut out = vec![0xAA];
    assert!(NETQUAKE.encode_server_cmd(&cmd, &mut out).is_err());
    assert_eq!(out, [0xAA], "a failed encode must leave the output untouched");

    // ...but NetQuake drops cosmetic fields it can't send.
    let alpha_only = ServerCmd::FastUpdate(EntityUpdate { alpha: Some(0.5), ..update });
    let ServerCmd::FastUpdate(decoded) = decode_one(
        &NETQUAKE,
        &encode(
            &NETQUAKE,
            &ServerCmd::FastUpdate(EntityUpdate {
                model_id: None,
                ..match alpha_only {
                    ServerCmd::FastUpdate(u) => u,
                    _ => unreachable!(),
                }
            }),
        ),
    ) else {
        panic!()
    };
    assert_eq!(decoded.alpha, None);
}

#[test]
fn fitzquake_large_frame_update() {
    let cmd =
        ServerCmd::FastUpdate(EntityUpdate { frame_id: Some(0x1234), ..EntityUpdate::empty(5) });
    let ServerCmd::FastUpdate(decoded) = decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &cmd)) else {
        panic!()
    };
    assert_eq!(decoded.frame_id, Some(0x1234));

    // NetQuake sends the low byte.
    let ServerCmd::FastUpdate(decoded) = decode_one(&NETQUAKE, &encode(&NETQUAKE, &cmd)) else {
        panic!()
    };
    assert_eq!(decoded.frame_id, Some(0x34));
}

#[test]
fn fitzquake_large_sound() {
    let cmd = ServerCmd::Sound {
        volume: None,
        attenuation: None,
        entity_id: 9000,
        channel: 2,
        sound_id: 300,
        position: ORIGIN,
    };
    let bytes = [6, 24, 0x28, 0x23, 2, 0x2C, 0x01, 8, 0, 240, 255, 28, 0];
    assert_eq!(encode(&FITZQUAKE, &cmd), bytes);
    assert_eq!(decode_one(&FITZQUAKE, &bytes), cmd);

    assert!(matches!(
        NETQUAKE.encode_server_cmd(&cmd, &mut Vec::new()),
        Err(EncodeError::Unrepresentable { .. })
    ));
}

#[test]
fn fitzquake_spawn_baseline2() {
    let state = EntityState {
        model_id: 300,
        frame_id: 1,
        origin: ORIGIN,
        alpha: 0.0,
        ..EntityState::uninitialized()
    };
    let cmd = ServerCmd::SpawnBaseline { ent_id: 7, state: state.clone() };
    // LARGE_MODEL | ALPHA
    let bytes = [42, 7, 0, 5, 0x2C, 0x01, 1, 0, 0, 8, 0, 0, 240, 255, 0, 28, 0, 0, 1];
    assert_eq!(encode(&FITZQUAKE, &cmd), bytes);
    assert_eq!(decode_one(&FITZQUAKE, &bytes), cmd);

    // NetQuake sends the low byte of the model, and no alpha.
    let ServerCmd::SpawnBaseline { state: decoded, .. } =
        decode_one(&NETQUAKE, &encode(&NETQUAKE, &cmd))
    else {
        panic!()
    };
    assert_eq!(decoded, EntityState { model_id: 44, alpha: DEFAULT_ALPHA, ..state.clone() });

    // A static entity with a large frame.
    let cmd = ServerCmd::SpawnStatic { state: EntityState { frame_id: 1000, ..state } };
    let bytes = encode(&FITZQUAKE, &cmd);
    assert_eq!(bytes[0], 43);
    assert_eq!(decode_one(&FITZQUAKE, &bytes), cmd);
}

#[test]
fn fitzquake_static_sound2() {
    let cmd =
        ServerCmd::StaticSound { origin: ORIGIN, sound_id: 1000, volume: 255, attenuation: 64 };
    let bytes = encode(&FITZQUAKE, &cmd);
    assert_eq!(bytes[0], 44);
    assert_eq!(decode_one(&FITZQUAKE, &bytes), cmd);
    assert!(NETQUAKE.encode_server_cmd(&cmd, &mut Vec::new()).is_err());
}

#[test]
fn fitzquake_extended_client_data() {
    let data = PlayerData { ammo: 300, ..player_data_min() };
    let cmd = ServerCmd::PlayerData(data.clone());
    // ITEMS | EXTEND1 | AMMO2
    let bytes = [15, 0x00, 0x82, 0x04, 0, 0, 0, 0, 236, 255, 44, 0, 0, 0, 0, 0, 1];
    assert_eq!(encode(&FITZQUAKE, &cmd), bytes);
    assert_eq!(decode_one(&FITZQUAKE, &bytes), cmd);

    let full = PlayerData {
        weapon_frame: Some(0x1FF),
        armor: Some(0x2FF),
        weapon_model_id: Some(0x3FF),
        ammo_shells: 0x400,
        ammo_nails: 0x500,
        ammo_rockets: 0x600,
        ammo_cells: 0x700,
        weapon_alpha: 0.0,
        ..player_data_full()
    };
    let cmd = ServerCmd::PlayerData(full.clone());
    assert_eq!(decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &cmd)), cmd);

    // NetQuake sends the low bytes.
    let ServerCmd::PlayerData(decoded) = decode_one(&NETQUAKE, &encode(&NETQUAKE, &cmd)) else {
        panic!()
    };
    assert_eq!(decoded.armor, Some(0xFF));
    assert_eq!(decoded.ammo_cells, 0);
    assert_eq!(decoded.weapon_alpha, DEFAULT_ALPHA);
}

#[test]
fn fitzquake_move_angles() {
    let bytes =
        [3, 0, 64, 154, 68, 0x00, 0x40, 0x00, 0xC0, 0x1C, 0x07, 200, 0, 162, 254, 0, 0, 5, 10];
    assert_eq!(encode_client(&FITZQUAKE, &client_move()), bytes);

    let ClientCmd::Move { angles, .. } = decode_client_one(&FITZQUAKE, &bytes) else { panic!() };
    assert!(
        (angles.yaw_deg - -90.0).abs() < 0.01 && (angles.roll_deg - 10.0).abs() < 0.01,
        "{angles:?}"
    );
}

#[test]
fn fitzquake_only_commands() {
    let skybox = ServerCmd::Skybox { name: QString::from("mysky") };
    let fog = ServerCmd::Fog { density: 0.2, color: [0.0, 0.5, 1.0], time: 2.5 };

    assert_eq!(encode(&FITZQUAKE, &skybox), b"\x25mysky\0");
    assert_eq!(decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &skybox)), skybox);
    assert_eq!(encode(&FITZQUAKE, &fog), [41, 51, 0, 128, 255, 250, 0]);
    let ServerCmd::Fog { density, color, time } = decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &fog))
    else {
        panic!()
    };
    assert_eq!((density, color[2], time), (0.2, 1.0, 2.5));
    assert_eq!(encode(&FITZQUAKE, &ServerCmd::BonusFlash), [40]);

    assert!(NETQUAKE.encode_server_cmd(&skybox, &mut Vec::new()).is_err());
    assert!(NETQUAKE.encode_server_cmd(&fog, &mut Vec::new()).is_err());
    // NetQuake does what QuakeC would without `svc_bf`.
    assert_eq!(
        decode_one(&NETQUAKE, &encode(&NETQUAKE, &ServerCmd::BonusFlash)),
        ServerCmd::StuffText { text: QString::from("bf\n") }
    );
    // ...and doesn't know FitzQuake's commands.
    assert!(ServerCmdDecoder::new(&NETQUAKE).decode(&mut &[40u8][..]).is_err());
}

#[test]
fn decoder_switches_protocol_on_server_info() {
    let server_info = ServerCmd::ServerInfo {
        max_clients: 1,
        game_type: GameType::CoOp,
        message: QString::from("level"),
        model_precache: vec!["maps/start.bsp".into()],
        sound_precache: vec![],
    };
    let update =
        ServerCmd::FastUpdate(EntityUpdate { model_id: Some(300), ..EntityUpdate::empty(1) });

    let mut bytes = encode(&FITZQUAKE, &server_info);
    bytes.extend(encode(&FITZQUAKE, &update));

    // Demos and connections start out as NetQuake.
    let mut decoder = ServerCmdDecoder::new(&NETQUAKE);
    let mut cmds = Vec::new();
    decoder.decode_all(&bytes, &mut cmds).unwrap();
    assert_eq!(cmds, [server_info, update]);
    assert_eq!(decoder.protocol().id(), "666");

    // `svc_version` switches too, and unknown versions are an error.
    let mut decoder = ServerCmdDecoder::new(&FITZQUAKE);
    decoder.decode(&mut &encode(&NETQUAKE, &ServerCmd::Version { version: 15 })[..]).unwrap();
    assert_eq!(decoder.protocol().id(), "15");
    assert!(matches!(
        decoder.decode(&mut &encode(&NETQUAKE, &ServerCmd::Version { version: 1000 })[..]),
        Err(NetError::UnrecognizedProtocol { version: 1000, .. })
    ));
}

/// QuakeSpasm's protocol flags for protocol 999: `PRFL_INT32COORD | PRFL_SHORTANGLE`.
const QS_FLAGS: [u8; 4] = [0x82, 0, 0, 0];

#[test]
fn rmq_server_info_golden() {
    let (_, cmd, netquake_bytes) =
        golden_server().into_iter().find(|(n, ..)| *n == "server_info").unwrap();
    // As NetQuake, with the version and then the protocol flags.
    let mut bytes = vec![11, 0xE7, 0x03, 0, 0];
    bytes.extend(QS_FLAGS);
    bytes.extend(&netquake_bytes[5..]);

    assert_eq!(encode(&RMQ, &cmd), bytes);
    assert_eq!(decode_one(&NETQUAKE, &bytes), cmd);
}

#[test]
fn rmq_coords_and_angles_golden() {
    // Angles are shorts (`PRFL_SHORTANGLE`).
    let set_angle = ServerCmd::SetAngle { angles: [90.0, -90.0, 45.0].into() };
    let bytes = [10, 0x00, 0x40, 0x00, 0xC0, 0x00, 0x20];
    assert_eq!(encode(&RMQ, &set_angle), bytes);
    assert_eq!(decode_one(&RMQ, &bytes), set_angle);

    // Coords are 28.4 fixed-point ints (`PRFL_INT32COORD`).
    let particle = ServerCmd::Particle {
        origin: ORIGIN,
        direction: Vec3::new(1.0, -0.5, 0.25),
        count: 20,
        color: 73,
    };
    let bytes = [18, 16, 0, 0, 0, 224, 255, 255, 255, 56, 0, 0, 0, 16, 248, 4, 20, 73];
    assert_eq!(encode(&RMQ, &particle), bytes);
    assert_eq!(decode_one(&RMQ, &bytes), particle);

    // Entity updates use both.
    let update = ServerCmd::FastUpdate(EntityUpdate {
        origin_x: Some(1.0),
        yaw: Some(90.0),
        ..EntityUpdate::empty(5)
    });
    // SIGNAL | ORIGIN_X | YAW
    let bytes = [0x92, 5, 16, 0, 0, 0, 0x00, 0x40];
    assert_eq!(encode(&RMQ, &update), bytes);
    assert_eq!(decode_one(&RMQ, &bytes), update);

    // ...as does QuakeC's `WriteCoord` and `WriteAngle`.
    let mut out = Vec::new();
    RMQ.write_coord(&mut out, -2.0);
    RMQ.write_angle(&mut out, -90.0);
    assert_eq!(out, [224, 255, 255, 255, 0x00, 0xC0]);
}

#[test]
fn rmq_is_fitzquake_superset() {
    for (name, cmd, _) in golden_server() {
        let decoded = decode_one(&RMQ, &encode(&RMQ, &cmd));
        // Values that survive FitzQuake's quantisation survive RMQ's.
        if decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &cmd)) == cmd {
            assert_eq!(decoded, cmd, "{name}");
        }
    }

    for (name, cmd) in [
        ("skybox", ServerCmd::Skybox { name: QString::from("mysky") }),
        ("bonus_flash", ServerCmd::BonusFlash),
        (
            "large_sound",
            ServerCmd::Sound {
                volume: None,
                attenuation: None,
                entity_id: 9000,
                channel: 2,
                sound_id: 300,
                position: ORIGIN,
            },
        ),
        (
            "extended_update",
            ServerCmd::FastUpdate(EntityUpdate {
                model_id: Some(300),
                alpha: Some(0.5),
                ..EntityUpdate::empty(5)
            }),
        ),
    ] {
        assert_eq!(
            decode_one(&RMQ, &encode(&RMQ, &cmd)),
            decode_one(&FITZQUAKE, &encode(&FITZQUAKE, &cmd)),
            "{name}"
        );
    }
}

#[test]
fn rmq_move_angles() {
    // As FitzQuake: `PRFL_SHORTANGLE` doesn't change `clc_move`, which already uses shorts.
    assert_eq!(encode_client(&RMQ, &client_move()), encode_client(&FITZQUAKE, &client_move()));
}

#[test]
fn rmq_decoder_switches_on_server_info() {
    let server_info = ServerCmd::ServerInfo {
        max_clients: 1,
        game_type: GameType::CoOp,
        message: QString::from("level"),
        model_precache: vec!["maps/start.bsp".into()],
        sound_precache: vec![],
    };
    let particle = ServerCmd::Particle {
        origin: Vec3::new(5000.0, -0.0625, 0.0),
        direction: Vec3::ZERO,
        count: 1,
        color: 0,
    };

    let mut bytes = encode(&RMQ, &server_info);
    bytes.extend(encode(&RMQ, &particle));

    let mut decoder = ServerCmdDecoder::new(&NETQUAKE);
    let mut cmds = Vec::new();
    decoder.decode_all(&bytes, &mut cmds).unwrap();
    // The coords are out of range and too precise for NetQuake's encoding.
    assert_eq!(cmds, [server_info, particle]);
    assert_eq!(decoder.protocol().id(), "999");
}

#[test]
fn rmq_protocol_flags() {
    let cmd = ServerCmd::ServerInfo {
        max_clients: 1,
        game_type: GameType::CoOp,
        message: QString::from("level"),
        model_precache: vec![],
        sound_precache: vec![],
    };
    let with_flags = |flags: u32| {
        let mut bytes = encode(&RMQ, &cmd);
        bytes[5..9].copy_from_slice(&flags.to_le_bytes());
        bytes
    };

    // `PRFL_EDICTSCALE` and `PRFL_ALPHASANITY` don't change the encoding.
    for flags in [0x82, 0x82 | 0x20, 0x82 | 0x40] {
        decode_one(&NETQUAKE, &with_flags(flags));
    }

    // TODO: Only QuakeSpasm's protocol flags are supported for now.
    // None, `PRFL_FLOATANGLE`, `PRFL_24BITCOORD`, `PRFL_FLOATCOORD`, `PRFL_MOREFLAGS`
    for flags in [0, 0x84, 0x8A, 0x92, 0x8000_0082] {
        assert!(
            matches!(
                ServerCmdDecoder::new(&NETQUAKE).decode(&mut &with_flags(flags)[..]),
                Err(NetError::UnsupportedProtocolFlags { version: 999, flags: f, .. }) if f == flags
            ),
            "{flags:#x}"
        );
    }
}

mod buf {
    use std::io::Write as _;

    use super::*;

    /// A temp entity, written byte by byte as QuakeC would.
    fn write_temp_entity(buf: &mut ServerMessageBuf, protocol: &dyn NetProtocol) {
        let mut raw = buf.raw();
        raw.write_all(&[23, 3]).unwrap();
        for c in ORIGIN.to_array() {
            raw.write_coord(protocol, c);
        }
    }

    fn temp_entity() -> ServerCmd {
        ServerCmd::TempEntity {
            temp_entity: TempEntity::Point { kind: PointEntityKind::Explosion, origin: ORIGIN },
        }
    }

    fn interleaved() -> (ServerMessageBuf, Vec<ServerCmd>) {
        let print = ServerCmd::Print { text: QString::from("hi") };
        let sound = golden_server().swap_remove(6).1;
        let update = golden_server().into_iter().find(|(n, ..)| *n == "update_short").unwrap().1;

        let mut buf = ServerMessageBuf::new();
        buf.push(print.clone());
        write_temp_entity(&mut buf, &NETQUAKE);
        write_temp_entity(&mut buf, &NETQUAKE);
        buf.push(sound.clone());
        buf.push(update.clone());
        write_temp_entity(&mut buf, &NETQUAKE);

        let cmds = vec![print, temp_entity(), temp_entity(), sound, update, temp_entity()];
        (buf, cmds)
    }

    #[test]
    fn encodes_in_order() {
        let (buf, cmds) = interleaved();

        let mut expected = Vec::new();
        for cmd in &cmds {
            expected.extend(encode(&NETQUAKE, cmd));
        }

        assert_eq!(buf.to_bytes(&NETQUAKE), expected);
    }

    #[test]
    fn adjacent_raw_writes_merge() {
        let (buf, _) = interleaved();
        // Print, 2 temp entities, sound, update, temp entity
        assert_eq!(buf.segments().len(), 5);

        let mut a = ServerMessageBuf::new();
        a.extend_raw(&[1, 2]);
        let mut b = ServerMessageBuf::new();
        b.extend_raw(&[3]);
        b.push(ServerCmd::NoOp);
        b.extend_raw(&[4]);
        a.append(&b);

        assert_eq!(
            a.segments().collect::<Vec<_>>(),
            [SegmentRef::Raw(&[1, 2, 3]), SegmentRef::Cmd(&ServerCmd::NoOp), SegmentRef::Raw(&[4])]
        );

        a.clear();
        assert!(a.is_empty());
        assert_eq!(a.to_bytes(&NETQUAKE), []);
    }

    #[test]
    fn decoding_without_encoding_matches_round_trip() {
        let (buf, cmds) = interleaved();

        for protocol in [&NETQUAKE as &'static dyn NetProtocol, &FITZQUAKE] {
            let mut structured = Vec::new();
            buf.decode_into(&mut ServerCmdDecoder::new(protocol), &mut structured);

            let mut round_trip = Vec::new();
            ServerCmdDecoder::new(protocol)
                .decode_all(&buf.to_bytes(protocol), &mut round_trip)
                .unwrap();

            assert_eq!(structured, round_trip);
            assert_eq!(structured, cmds);
        }
    }

    #[test]
    fn malformed_raw_bytes_only_drop_their_segment() {
        let mut buf = ServerMessageBuf::new();
        buf.push(ServerCmd::Print { text: QString::from("hi") });
        // `svc_time` with a truncated float.
        buf.extend_raw(&[7, 1, 2]);
        buf.push(ServerCmd::KilledMonster);

        let mut cmds = Vec::new();
        buf.decode_into(&mut ServerCmdDecoder::new(&NETQUAKE), &mut cmds);
        assert_eq!(
            cmds,
            [ServerCmd::Print { text: QString::from("hi") }, ServerCmd::KilledMonster]
        );
    }

    #[test]
    fn payloads() {
        let (buf, cmds) = interleaved();

        for skip in [false, true] {
            let payload = ServerPayload::new(&FITZQUAKE, buf.clone(), skip);
            assert_eq!(matches!(payload, ServerPayload::Structured { .. }), skip);

            // The decoder starts out as NetQuake, and a structured payload says what it is.
            let mut decoder = ServerCmdDecoder::new(&NETQUAKE);
            let mut decoded = Vec::new();
            payload.decode_into(&mut decoder, &mut decoded);
            assert_eq!(decoded, cmds);
        }

        let move_cmd = client_move();
        for skip in [false, true] {
            let decoded =
                ClientPayload::Structured(vec![move_cmd.clone()].into()).decode(&FITZQUAKE, skip);
            let [ClientCmd::Move { angles, .. }] = decoded.as_slice() else { panic!() };
            if skip {
                assert_eq!(*angles, [90.0, -90.0, 10.0].into());
            } else {
                // Quantised by the round trip.
                assert!((angles.roll_deg - 10.0).abs() < 0.01);
            }
        }
    }
}

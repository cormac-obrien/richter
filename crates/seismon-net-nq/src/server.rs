//! Server-to-client messages.

use bevy_math::Vec3;
use byteorder::{LittleEndian, ReadBytesExt};
use num::FromPrimitive;
use num_derive::FromPrimitive;
use seismon_net::{
    BeamEntityKind, ClientStat, DEFAULT_ALPHA, DEFAULT_SCALE, Decoded, EncodeError, EntityEffects,
    EntityState, EntityUpdate, GameType, ItemFlags, NetError, PlayerColor, PlayerData,
    PointEntityKind, ServerCmd, SignOnStage, TempEntity,
};

use crate::{
    Nq, NqVariant,
    codec::*,
    consts::*,
    flags::{
        BaselineFlags, ClientUpdateFlags, ProtocolFlags, QS_PROTOCOL_FLAGS, SoundFlags, UpdateFlags,
    },
    protocol_for_version,
};

/// `svc_*`
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, FromPrimitive)]
pub(crate) enum ServerCmdCode {
    Bad = 0,
    NoOp = 1,
    Disconnect = 2,
    UpdateStat = 3,
    Version = 4,
    SetView = 5,
    Sound = 6,
    Time = 7,
    Print = 8,
    StuffText = 9,
    SetAngle = 10,
    ServerInfo = 11,
    LightStyle = 12,
    UpdateName = 13,
    UpdateFrags = 14,
    PlayerData = 15,
    StopSound = 16,
    UpdateColors = 17,
    Particle = 18,
    Damage = 19,
    SpawnStatic = 20,
    // SpawnBinary = 21, // unused
    SpawnBaseline = 22,
    TempEntity = 23,
    SetPause = 24,
    SignOnStage = 25,
    CenterPrint = 26,
    KilledMonster = 27,
    FoundSecret = 28,
    StaticSound = 29,
    Intermission = 30,
    Finale = 31,
    CdTrack = 32,
    SellScreen = 33,
    Cutscene = 34,
    // FitzQuake
    Skybox = 37,
    BonusFlash = 40,
    Fog = 41,
    SpawnBaseline2 = 42,
    SpawnStatic2 = 43,
    StaticSound2 = 44,
}

impl ServerCmdCode {
    fn is_fitzquake(self) -> bool {
        self >= Self::Skybox
    }
}

/// Numeric codes used to identify the type of a temporary entity.
#[derive(Debug, Eq, FromPrimitive, PartialEq)]
enum TempEntityCode {
    Spike = 0,
    SuperSpike = 1,
    Gunshot = 2,
    Explosion = 3,
    TarExplosion = 4,
    Lightning1 = 5,
    Lightning2 = 6,
    WizSpike = 7,
    KnightSpike = 8,
    Lightning3 = 9,
    LavaSplash = 10,
    Teleport = 11,
    ColorExplosion = 12,
    Grapple = 13,
}

/// The protocol flags that `protocol` sends in `svc_serverinfo`, if it sends any.
fn protocol_flags(protocol: &dyn seismon_net::NetProtocol) -> Option<u32> {
    // TODO: Only QuakeSpasm's protocol flags are supported, see `QS_PROTOCOL_FLAGS`.
    protocol.is(&crate::RMQ).then_some(QS_PROTOCOL_FLAGS.bits())
}

fn invalid<T>(what: &str, value: impl std::fmt::Debug) -> Result<T, NetError> {
    Err(NetError::invalid_data(format!("{what}: {value:?}")))
}

impl<V> Nq<V>
where
    V: NqVariant,
{
    /// Checks that `value` fits in a `u16`.
    fn u16(value: u32, what: &'static str) -> Result<u16, EncodeError> {
        u16::try_from(value).map_err(|_| Self::unrepresentable(what))
    }

    /// Checks that `value` fits in a `u8`.
    fn u8(value: u32, what: &'static str) -> Result<u8, EncodeError> {
        u8::try_from(value).map_err(|_| Self::unrepresentable(what))
    }

    pub(crate) fn encode_server(cmd: &ServerCmd, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        use ServerCmdCode as Code;

        let code = |out: &mut Vec<u8>, code: Code| write_u8(out, code as u8);

        match *cmd {
            ServerCmd::Bad => code(out, Code::Bad),
            ServerCmd::NoOp => code(out, Code::NoOp),
            ServerCmd::Disconnect => code(out, Code::Disconnect),

            ServerCmd::UpdateStat { stat, value } => {
                code(out, Code::UpdateStat);
                write_u8(out, stat as u8);
                write_i32(out, value);
            }

            ServerCmd::Version { version } => {
                code(out, Code::Version);
                write_i32(out, version);
            }

            ServerCmd::SetView { ent_id } => {
                code(out, Code::SetView);
                write_u16(out, Self::u16(ent_id, "an entity number above 65535")?);
            }

            ServerCmd::Sound { volume, attenuation, entity_id, channel, sound_id, position } => {
                let mut flags = SoundFlags::empty();
                flags.set(SoundFlags::VOLUME, volume.is_some());
                flags.set(SoundFlags::ATTENUATION, attenuation.is_some());

                let large_entity = entity_id > MAX_SOUND_ENTITY || !(0..8).contains(&channel);
                let large_sound = sound_id > u8::MAX as u32;
                if (large_entity || large_sound) && !V::FITZQUAKE {
                    return Err(Self::unrepresentable(
                        "a sound with an entity above 8191, a channel above 7 or an index above 255",
                    ));
                }
                flags.set(SoundFlags::LARGE_ENTITY, large_entity);
                flags.set(SoundFlags::LARGE_SOUND, large_sound);

                code(out, Code::Sound);
                write_u8(out, flags.bits());

                if let Some(v) = volume {
                    write_u8(out, sat_u8(v));
                }

                if let Some(a) = attenuation {
                    write_u8(out, (a * SOUND_ATTENUATION_WRITE_FACTOR as f32) as u8);
                }

                if large_entity {
                    write_u16(out, Self::u16(entity_id, "a sound with an entity above 65535")?);
                    write_u8(out, Self::u8(channel as u32, "a sound channel above 255")?);
                } else {
                    // The entity and channel fields are combined in Sound commands.
                    write_i16(out, (entity_id as i16) << 3 | channel as i16 & 0b111);
                }

                if large_sound {
                    write_u16(out, Self::u16(sound_id, "a sound index above 65535")?);
                } else {
                    write_u8(out, sound_id as u8);
                }

                write_coord_vector3::<V>(out, position);
            }

            ServerCmd::Time { time } => {
                code(out, Code::Time);
                write_f32(out, time);
            }

            ServerCmd::Print { ref text } => {
                code(out, Code::Print);
                write_string(out, &text.raw);
            }

            ServerCmd::StuffText { ref text } => {
                code(out, Code::StuffText);
                write_string(out, &text.raw);
            }

            ServerCmd::SetAngle { angles } => {
                code(out, Code::SetAngle);
                write_angle_vector3::<V>(out, angles);
            }

            ServerCmd::ServerInfo {
                max_clients,
                game_type,
                ref message,
                ref model_precache,
                ref sound_precache,
            } => {
                if model_precache.len() >= V::LIMITS.max_models
                    || sound_precache.len() >= V::LIMITS.max_sounds
                {
                    return Err(Self::unrepresentable("this many precached models or sounds"));
                }

                code(out, Code::ServerInfo);
                write_i32(out, V::VERSION);
                if let Some(flags) = V::PROTOCOL_FLAGS {
                    write_u32(out, flags);
                }
                write_u8(out, sat_u8(max_clients));
                write_u8(out, game_type as u8);
                write_string(out, &message.raw);

                for model_name in model_precache {
                    write_string(out, model_name.as_bytes());
                }
                write_u8(out, 0);

                for sound_name in sound_precache {
                    write_string(out, sound_name.as_bytes());
                }
                write_u8(out, 0);
            }

            ServerCmd::LightStyle { id, ref value } => {
                code(out, Code::LightStyle);
                write_u8(out, Self::u8(id, "a lightstyle above 255")?);
                write_string(out, &value.raw);
            }

            ServerCmd::UpdateName { player_id, ref new_name } => {
                code(out, Code::UpdateName);
                write_u8(out, Self::u8(player_id, "a player above 255")?);
                write_string(out, &new_name.raw);
            }

            ServerCmd::UpdateFrags { player_id, new_frags } => {
                code(out, Code::UpdateFrags);
                write_u8(out, Self::u8(player_id, "a player above 255")?);
                write_i16(out, new_frags as i16);
            }

            ServerCmd::PlayerData(ref data) => {
                code(out, Code::PlayerData);
                Self::encode_player_data(data, out);
            }

            ServerCmd::StopSound { entity_id, channel } => {
                if entity_id > MAX_SOUND_ENTITY {
                    return Err(Self::unrepresentable("stopping a sound on an entity above 8191"));
                }

                code(out, Code::StopSound);
                write_u16(out, (entity_id as u16) << 3 | channel as u16 & 0b111);
            }

            ServerCmd::UpdateColors { player_id, new_colors } => {
                code(out, Code::UpdateColors);
                write_u8(out, Self::u8(player_id, "a player above 255")?);
                write_u8(out, new_colors.bits());
            }

            ServerCmd::Particle { origin, direction, count, color } => {
                code(out, Code::Particle);
                write_coord_vector3::<V>(out, origin);

                for i in 0..3 {
                    write_i8(
                        out,
                        match direction[i] * PARTICLE_DIRECTION_WRITE_FACTOR {
                            d if d > i8::MAX as f32 => i8::MAX,
                            d if d < i8::MIN as f32 => i8::MIN,
                            d => d as i8,
                        },
                    );
                }

                write_u8(out, sat_u8(count));
                write_u8(out, low_byte(color));
            }

            ServerCmd::Damage { armor, blood, source } => {
                code(out, Code::Damage);
                write_u8(out, sat_u8(armor));
                write_u8(out, sat_u8(blood));
                write_coord_vector3::<V>(out, source);
            }

            ServerCmd::SpawnStatic { ref state } => {
                let bits = Self::baseline_flags(state)?;
                code(out, if bits.is_empty() { Code::SpawnStatic } else { Code::SpawnStatic2 });
                Self::encode_baseline(state, bits, out);
            }

            ServerCmd::SpawnBaseline { ent_id, ref state } => {
                let ent_id = Self::u16(ent_id, "an entity number above 65535")?;
                let bits = Self::baseline_flags(state)?;
                code(out, if bits.is_empty() { Code::SpawnBaseline } else { Code::SpawnBaseline2 });
                write_u16(out, ent_id);
                Self::encode_baseline(state, bits, out);
            }

            ServerCmd::TempEntity { ref temp_entity } => {
                code(out, Code::TempEntity);
                Self::encode_temp_entity(temp_entity, out)?;
            }

            ServerCmd::SetPause { paused } => {
                code(out, Code::SetPause);
                write_u8(out, paused as u8);
            }

            ServerCmd::SignOnStage { stage } => {
                code(out, Code::SignOnStage);
                write_u8(out, stage as u8);
            }

            ServerCmd::CenterPrint { ref text } => {
                code(out, Code::CenterPrint);
                write_string(out, &text.raw);
            }

            ServerCmd::KilledMonster => code(out, Code::KilledMonster),
            ServerCmd::FoundSecret => code(out, Code::FoundSecret),

            ServerCmd::StaticSound { origin, sound_id, volume, attenuation } => {
                let large_sound = sound_id > u8::MAX as u32;
                if large_sound && !V::FITZQUAKE {
                    return Err(Self::unrepresentable("a sound index above 255"));
                }

                code(out, if large_sound { Code::StaticSound2 } else { Code::StaticSound });
                write_coord_vector3::<V>(out, origin);
                if large_sound {
                    write_u16(out, Self::u16(sound_id, "a sound index above 65535")?);
                } else {
                    write_u8(out, sound_id as u8);
                }
                write_u8(out, sat_u8(volume));
                write_u8(out, sat_u8(attenuation));
            }

            ServerCmd::Intermission => code(out, Code::Intermission),

            ServerCmd::Finale { ref text } => {
                code(out, Code::Finale);
                write_string(out, &text.raw);
            }

            ServerCmd::CdTrack { track, loop_ } => {
                code(out, Code::CdTrack);
                write_u8(out, Self::u8(track, "a CD track above 255")?);
                write_u8(out, Self::u8(loop_, "a CD track above 255")?);
            }

            ServerCmd::SellScreen => code(out, Code::SellScreen),

            ServerCmd::Cutscene { ref text } => {
                code(out, Code::Cutscene);
                write_string(out, &text.raw);
            }

            ServerCmd::Skybox { ref name } => {
                if !V::FITZQUAKE {
                    return Err(Self::unrepresentable("skyboxes"));
                }

                code(out, Code::Skybox);
                write_string(out, &name.raw);
            }

            ServerCmd::BonusFlash => {
                if V::FITZQUAKE {
                    code(out, Code::BonusFlash);
                } else {
                    // What QuakeC does without `svc_bf`.
                    code(out, Code::StuffText);
                    write_string(out, b"bf\n");
                }
            }

            ServerCmd::Fog { density, color, time } => {
                if !V::FITZQUAKE {
                    return Err(Self::unrepresentable("fog"));
                }

                code(out, Code::Fog);
                write_u8(out, unit_to_byte(density));
                for channel in color {
                    write_u8(out, unit_to_byte(channel));
                }
                write_i16(out, sat_i16((time * 100.0).round() as i32));
            }

            ServerCmd::FastUpdate(ref update) => Self::encode_update(update, out)?,
        }

        Ok(())
    }

    pub(crate) fn decode_server(reader: Reader) -> Result<Option<Decoded>, NetError> {
        use ServerCmdCode as Code;

        let Some(&code_byte) = reader.first() else {
            return Ok(None);
        };

        if code_byte & FAST_UPDATE_FLAG != 0 {
            return Ok(Some(ServerCmd::FastUpdate(Self::decode_update(reader)?).into()));
        }

        *reader = &reader[1..];

        let code = match Code::from_u8(code_byte) {
            Some(code) if V::FITZQUAKE || !code.is_fitzquake() => code,
            _ => return invalid("server command code", code_byte),
        };

        let cmd = match code {
            Code::Bad => ServerCmd::Bad,
            Code::NoOp => ServerCmd::NoOp,
            Code::Disconnect => ServerCmd::Disconnect,

            Code::UpdateStat => {
                let stat_id = reader.read_u8()?;
                let Some(stat) = ClientStat::from_u8(stat_id) else {
                    return invalid("value for ClientStat", stat_id);
                };
                let value = reader.read_i32::<LittleEndian>()?;

                ServerCmd::UpdateStat { stat, value }
            }

            Code::Version => {
                let version = reader.read_i32::<LittleEndian>()?;
                let Some(protocol) = protocol_for_version(version) else {
                    return Err(NetError::UnrecognizedProtocol {
                        version,
                        backtrace: snafu::Backtrace::capture(),
                    });
                };

                return Ok(Some(Decoded {
                    cmd: ServerCmd::Version { version },
                    switch_to: Some(protocol),
                }));
            }

            Code::SetView => ServerCmd::SetView { ent_id: reader.read_u16::<LittleEndian>()? as _ },

            Code::Sound => {
                let flags_bits = reader.read_u8()?;
                let Some(flags) = SoundFlags::from_bits(flags_bits) else {
                    return invalid("SoundFlags", flags_bits);
                };

                let volume = match flags.contains(SoundFlags::VOLUME) {
                    true => Some(reader.read_u8()? as u32),
                    false => None,
                };

                let attenuation = match flags.contains(SoundFlags::ATTENUATION) {
                    true => Some(reader.read_u8()? as f32 * SOUND_ATTENUATION_READ_FACTOR),
                    false => None,
                };

                let (entity_id, channel) = if flags.contains(SoundFlags::LARGE_ENTITY) {
                    (reader.read_u16::<LittleEndian>()? as u32, reader.read_u8()? as i32)
                } else {
                    let entity_channel = reader.read_i16::<LittleEndian>()?;
                    (((entity_channel as u16) >> 3) as u32, (entity_channel & 0b111) as i32)
                };

                let sound_id = if flags.contains(SoundFlags::LARGE_SOUND) {
                    reader.read_u16::<LittleEndian>()? as u32
                } else {
                    reader.read_u8()? as u32
                };

                let position = read_coord_vector3::<V>(reader)?;

                ServerCmd::Sound { volume, attenuation, entity_id, channel, sound_id, position }
            }

            Code::Time => ServerCmd::Time { time: reader.read_f32::<LittleEndian>()? },
            Code::Print => ServerCmd::Print { text: read_string(reader)? },
            Code::StuffText => ServerCmd::StuffText { text: read_string(reader)? },
            Code::SetAngle => ServerCmd::SetAngle { angles: read_angle_vector3::<V>(reader)? },

            Code::ServerInfo => {
                let version = reader.read_i32::<LittleEndian>()?;
                let Some(protocol) = protocol_for_version(version) else {
                    return Err(NetError::UnrecognizedProtocol {
                        version,
                        backtrace: snafu::Backtrace::capture(),
                    });
                };

                if let Some(expected) = protocol_flags(protocol) {
                    let flags = reader.read_u32::<LittleEndian>()?;
                    // `EDICTSCALE` and `ALPHASANITY` don't change the encoding.
                    let ignored = (ProtocolFlags::EDICT_SCALE | ProtocolFlags::ALPHA_SANITY).bits();
                    if flags & !ignored != expected {
                        return Err(NetError::UnsupportedProtocolFlags {
                            version,
                            flags,
                            backtrace: snafu::Backtrace::capture(),
                        });
                    }
                }

                let max_clients = reader.read_u8()? as u32;
                let game_type_code = reader.read_u8()?;
                let Some(game_type) = GameType::from_u8(game_type_code) else {
                    return invalid("game type", game_type_code);
                };

                let message = read_string(reader)?;

                let mut read_list = || -> Result<Vec<String>, NetError> {
                    let mut list = Vec::new();
                    loop {
                        let name = read_string(reader)?.into_string();
                        if name.is_empty() {
                            break Ok(list);
                        }
                        list.push(name);
                    }
                };

                let model_precache = read_list()?;
                let sound_precache = read_list()?;

                return Ok(Some(Decoded {
                    cmd: ServerCmd::ServerInfo {
                        max_clients,
                        game_type,
                        message,
                        model_precache,
                        sound_precache,
                    },
                    switch_to: Some(protocol),
                }));
            }

            Code::LightStyle => {
                let id = reader.read_u8()? as u32;
                let value = read_string(reader)?;
                ServerCmd::LightStyle { id, value }
            }

            Code::UpdateName => {
                let player_id = reader.read_u8()? as u32;
                let new_name = read_string(reader)?;
                ServerCmd::UpdateName { player_id, new_name }
            }

            Code::UpdateFrags => {
                let player_id = reader.read_u8()? as u32;
                let new_frags = reader.read_i16::<LittleEndian>()? as i32;
                ServerCmd::UpdateFrags { player_id, new_frags }
            }

            Code::PlayerData => ServerCmd::PlayerData(Self::decode_player_data(reader)?),

            Code::StopSound => {
                let entity_channel = reader.read_u16::<LittleEndian>()?;
                let entity_id = (entity_channel >> 3) as u32;
                let channel = (entity_channel & 0b111) as i32;

                ServerCmd::StopSound { entity_id, channel }
            }

            Code::UpdateColors => {
                let player_id = reader.read_u8()? as u32;
                let new_colors = PlayerColor::from_bits(reader.read_u8()?);

                ServerCmd::UpdateColors { player_id, new_colors }
            }

            Code::Particle => {
                let origin = read_coord_vector3::<V>(reader)?;

                let mut direction = Vec3::ZERO;
                for i in 0..3 {
                    direction[i] = reader.read_i8()? as f32 * PARTICLE_DIRECTION_READ_FACTOR;
                }

                let count = reader.read_u8()? as u32;
                let color = reader.read_u8()? as u32;

                ServerCmd::Particle { origin, direction, count, color }
            }

            Code::Damage => {
                let armor = reader.read_u8()? as u32;
                let blood = reader.read_u8()? as u32;
                let source = read_coord_vector3::<V>(reader)?;

                ServerCmd::Damage { armor, blood, source }
            }

            Code::SpawnStatic => {
                ServerCmd::SpawnStatic { state: Self::decode_baseline(reader, false)? }
            }
            Code::SpawnStatic2 => {
                ServerCmd::SpawnStatic { state: Self::decode_baseline(reader, true)? }
            }

            Code::SpawnBaseline | Code::SpawnBaseline2 => {
                let ent_id = reader.read_u16::<LittleEndian>()? as u32;
                let state = Self::decode_baseline(reader, code == Code::SpawnBaseline2)?;

                ServerCmd::SpawnBaseline { ent_id, state }
            }

            Code::TempEntity => {
                ServerCmd::TempEntity { temp_entity: Self::decode_temp_entity(reader)? }
            }

            Code::SetPause => {
                let paused = match reader.read_u8()? {
                    0 => false,
                    1 => true,
                    x => return invalid("setpause", x),
                };

                ServerCmd::SetPause { paused }
            }

            Code::SignOnStage => {
                let stage_num = reader.read_u8()?;
                let Some(stage) = SignOnStage::from_u8(stage_num) else {
                    return invalid("sign-on stage", stage_num);
                };

                ServerCmd::SignOnStage { stage }
            }

            Code::CenterPrint => ServerCmd::CenterPrint { text: read_string(reader)? },
            Code::KilledMonster => ServerCmd::KilledMonster,
            Code::FoundSecret => ServerCmd::FoundSecret,

            Code::StaticSound | Code::StaticSound2 => {
                let origin = read_coord_vector3::<V>(reader)?;
                let sound_id = match code {
                    Code::StaticSound2 => reader.read_u16::<LittleEndian>()? as u32,
                    _ => reader.read_u8()? as u32,
                };
                let volume = reader.read_u8()? as u32;
                let attenuation = reader.read_u8()? as u32;

                ServerCmd::StaticSound { origin, sound_id, volume, attenuation }
            }

            Code::Intermission => ServerCmd::Intermission,
            Code::Finale => ServerCmd::Finale { text: read_string(reader)? },

            Code::CdTrack => {
                let track = reader.read_u8()? as u32;
                let loop_ = reader.read_u8()? as u32;
                ServerCmd::CdTrack { track, loop_ }
            }

            Code::SellScreen => ServerCmd::SellScreen,
            Code::Cutscene => ServerCmd::Cutscene { text: read_string(reader)? },

            Code::Skybox => ServerCmd::Skybox { name: read_string(reader)? },
            Code::BonusFlash => ServerCmd::BonusFlash,

            Code::Fog => {
                let density = byte_to_unit(reader.read_u8()?);
                let color = [
                    byte_to_unit(reader.read_u8()?),
                    byte_to_unit(reader.read_u8()?),
                    byte_to_unit(reader.read_u8()?),
                ];
                let time = (reader.read_i16::<LittleEndian>()? as f32 / 100.0).max(0.0);

                ServerCmd::Fog { density, color, time }
            }
        };

        Ok(Some(cmd.into()))
    }

    fn encode_player_data(data: &PlayerData, out: &mut Vec<u8>) {
        let PlayerData {
            on_ground,
            in_water,
            view_height,
            ideal_pitch,
            punch_pitch,
            velocity_x,
            punch_yaw,
            velocity_y,
            punch_roll,
            velocity_z,
            items,
            weapon_frame,
            armor,
            weapon_model_id,
            health,
            ammo,
            ammo_shells,
            ammo_nails,
            ammo_rockets,
            ammo_cells,
            active_weapon,
            weapon_alpha,
        } = *data;

        type F = ClientUpdateFlags;

        let mut flags = F::empty();
        flags.set(F::VIEW_HEIGHT, view_height.is_some());
        flags.set(F::IDEAL_PITCH, ideal_pitch.is_some());
        flags.set(F::PUNCH_PITCH, punch_pitch.is_some());
        flags.set(F::VELOCITY_X, velocity_x.is_some());
        flags.set(F::PUNCH_YAW, punch_yaw.is_some());
        flags.set(F::VELOCITY_Y, velocity_y.is_some());
        flags.set(F::PUNCH_ROLL, punch_roll.is_some());
        flags.set(F::VELOCITY_Z, velocity_z.is_some());
        // items are always sent
        flags |= F::ITEMS;
        flags.set(F::ON_GROUND, on_ground);
        flags.set(F::IN_WATER, in_water);
        flags.set(F::WEAPON_FRAME, weapon_frame.is_some());
        flags.set(F::ARMOR, armor.is_some());
        flags.set(F::WEAPON, weapon_model_id.is_some());

        if V::FITZQUAKE {
            let high = |v: Option<u32>| v.is_some_and(|v| v > u8::MAX as u32);
            flags.set(F::WEAPON2, high(weapon_model_id));
            flags.set(F::ARMOR2, high(armor));
            flags.set(F::AMMO2, high(Some(ammo)));
            flags.set(F::SHELLS2, high(Some(ammo_shells)));
            flags.set(F::NAILS2, high(Some(ammo_nails)));
            flags.set(F::ROCKETS2, high(Some(ammo_rockets)));
            flags.set(F::CELLS2, high(Some(ammo_cells)));
            flags.set(F::WEAPON_FRAME2, high(weapon_frame));
            flags.set(F::WEAPON_ALPHA, weapon_alpha != DEFAULT_ALPHA);

            flags.set(F::EXTEND2, flags.bits() & 0xFF00_0000 != 0);
            flags.set(F::EXTEND1, flags.bits() & 0x00FF_0000 != 0);
        }

        write_u16(out, flags.bits() as u16);
        if flags.contains(F::EXTEND1) {
            write_u8(out, (flags.bits() >> 16) as u8);
        }
        if flags.contains(F::EXTEND2) {
            write_u8(out, (flags.bits() >> 24) as u8);
        }

        let write_angle_byte = |out: &mut Vec<u8>, v: Option<f32>| {
            if let Some(v) = v {
                write_u8(out, v as i32 as u8);
            }
        };
        let write_velocity = |out: &mut Vec<u8>, v: Option<f32>| {
            if let Some(v) = v {
                write_u8(out, (v * VELOCITY_WRITE_FACTOR) as i32 as u8);
            }
        };

        write_angle_byte(out, view_height);
        write_angle_byte(out, ideal_pitch);
        write_angle_byte(out, punch_pitch);
        write_velocity(out, velocity_x);
        write_angle_byte(out, punch_yaw);
        write_velocity(out, velocity_y);
        write_angle_byte(out, punch_roll);
        write_velocity(out, velocity_z);
        write_u32(out, items.bits());
        for v in [weapon_frame, armor, weapon_model_id].into_iter().flatten() {
            write_u8(out, low_byte(v));
        }
        write_i16(out, health as i16);
        for v in [ammo, ammo_shells, ammo_nails, ammo_rockets, ammo_cells, active_weapon] {
            write_u8(out, low_byte(v));
        }

        for (flag, v) in [
            (F::WEAPON2, weapon_model_id.unwrap_or_default()),
            (F::ARMOR2, armor.unwrap_or_default()),
            (F::AMMO2, ammo),
            (F::SHELLS2, ammo_shells),
            (F::NAILS2, ammo_nails),
            (F::ROCKETS2, ammo_rockets),
            (F::CELLS2, ammo_cells),
            (F::WEAPON_FRAME2, weapon_frame.unwrap_or_default()),
        ] {
            if flags.contains(flag) {
                write_u8(out, low_byte(v >> 8));
            }
        }
        if flags.contains(F::WEAPON_ALPHA) {
            write_u8(out, encode_alpha(weapon_alpha));
        }
    }

    fn decode_player_data(reader: Reader) -> Result<PlayerData, NetError> {
        type F = ClientUpdateFlags;

        let mut bits = reader.read_u16::<LittleEndian>()? as u32;
        if V::FITZQUAKE {
            if F::from_bits_retain(bits).contains(F::EXTEND1) {
                bits |= (reader.read_u8()? as u32) << 16;
            }
            if F::from_bits_retain(bits).contains(F::EXTEND2) {
                bits |= (reader.read_u8()? as u32) << 24;
            }
        }
        let Some(flags) = F::from_bits(bits) else {
            return invalid("client update flags", bits);
        };

        let read_if = |reader: Reader, flag: F, factor: f32| -> Result<Option<f32>, NetError> {
            Ok(match flags.contains(flag) {
                true => Some(reader.read_i8()? as f32 * factor),
                false => None,
            })
        };

        let view_height = read_if(reader, F::VIEW_HEIGHT, 1.0)?;
        let ideal_pitch = read_if(reader, F::IDEAL_PITCH, 1.0)?;
        let punch_pitch = read_if(reader, F::PUNCH_PITCH, 1.0)?;
        let velocity_x = read_if(reader, F::VELOCITY_X, VELOCITY_READ_FACTOR)?;
        let punch_yaw = read_if(reader, F::PUNCH_YAW, 1.0)?;
        let velocity_y = read_if(reader, F::VELOCITY_Y, VELOCITY_READ_FACTOR)?;
        let punch_roll = read_if(reader, F::PUNCH_ROLL, 1.0)?;
        let velocity_z = read_if(reader, F::VELOCITY_Z, VELOCITY_READ_FACTOR)?;

        let items_bits = reader.read_u32::<LittleEndian>()?;
        let Some(items) = ItemFlags::from_bits(items_bits) else {
            return invalid("ItemFlags", items_bits);
        };

        let read_byte_if = |reader: Reader, flag: F| -> Result<Option<u32>, NetError> {
            Ok(match flags.contains(flag) {
                true => Some(reader.read_u8()? as u32),
                false => None,
            })
        };

        let mut weapon_frame = read_byte_if(reader, F::WEAPON_FRAME)?;
        let mut armor = read_byte_if(reader, F::ARMOR)?;
        let mut weapon_model_id = read_byte_if(reader, F::WEAPON)?;

        let health = reader.read_i16::<LittleEndian>()? as i32;
        let mut ammo = reader.read_u8()? as u32;
        let mut ammo_shells = reader.read_u8()? as u32;
        let mut ammo_nails = reader.read_u8()? as u32;
        let mut ammo_rockets = reader.read_u8()? as u32;
        let mut ammo_cells = reader.read_u8()? as u32;
        let active_weapon = reader.read_u8()? as u32;

        for (flag, v) in [
            (F::WEAPON2, weapon_model_id.get_or_insert_default()),
            (F::ARMOR2, armor.get_or_insert_default()),
            (F::AMMO2, &mut ammo),
            (F::SHELLS2, &mut ammo_shells),
            (F::NAILS2, &mut ammo_nails),
            (F::ROCKETS2, &mut ammo_rockets),
            (F::CELLS2, &mut ammo_cells),
            (F::WEAPON_FRAME2, weapon_frame.get_or_insert_default()),
        ] {
            if flags.contains(flag) {
                *v |= (reader.read_u8()? as u32) << 8;
            }
        }
        // `get_or_insert_default` above shouldn't make absent values present.
        let present = |flag: F, v: Option<u32>| v.filter(|_| flags.contains(flag));
        let weapon_frame = present(F::WEAPON_FRAME, weapon_frame);
        let armor = present(F::ARMOR, armor);
        let weapon_model_id = present(F::WEAPON, weapon_model_id);

        let weapon_alpha = match flags.contains(F::WEAPON_ALPHA) {
            true => decode_alpha(reader.read_u8()?),
            false => DEFAULT_ALPHA,
        };

        Ok(PlayerData {
            on_ground: flags.contains(F::ON_GROUND),
            in_water: flags.contains(F::IN_WATER),
            view_height,
            ideal_pitch,
            punch_pitch,
            velocity_x,
            punch_yaw,
            velocity_y,
            punch_roll,
            velocity_z,
            items,
            weapon_frame,
            armor,
            weapon_model_id,
            health,
            ammo,
            ammo_shells,
            ammo_nails,
            ammo_rockets,
            ammo_cells,
            active_weapon,
            weapon_alpha,
        })
    }

    /// The flags for `svc_spawnbaseline2` and `svc_spawnstatic2`. Empty if the original messages
    /// suffice.
    fn baseline_flags(state: &EntityState) -> Result<BaselineFlags, EncodeError> {
        let mut bits = BaselineFlags::empty();

        // NetQuake sends only the low bytes, as QuakeSpasm does.
        if V::FITZQUAKE {
            if state.model_id > u8::MAX as u32 {
                Self::u16(state.model_id, "a model index above 65535")?;
                bits |= BaselineFlags::LARGE_MODEL;
            }
            bits.set(BaselineFlags::LARGE_FRAME, state.frame_id > u8::MAX as u32);
            bits.set(BaselineFlags::ALPHA, state.alpha != DEFAULT_ALPHA);
            // `B_SCALE` is a QuakeSpasm extension, which FitzQuake clients can't decode.
        }

        Ok(bits)
    }

    fn encode_baseline(state: &EntityState, bits: BaselineFlags, out: &mut Vec<u8>) {
        if !bits.is_empty() {
            write_u8(out, bits.bits());
        }

        if bits.contains(BaselineFlags::LARGE_MODEL) {
            write_u16(out, state.model_id as u16);
        } else {
            write_u8(out, low_byte(state.model_id));
        }

        if bits.contains(BaselineFlags::LARGE_FRAME) {
            write_u16(out, state.frame_id as u16);
        } else {
            write_u8(out, low_byte(state.frame_id));
        }

        write_u8(out, low_byte(state.colormap));
        write_u8(out, low_byte(state.skin_id));

        for i in 0..3 {
            write_coord::<V>(out, state.origin[i]);
            write_angle::<V>(out, state.angles[i]);
        }

        if bits.contains(BaselineFlags::ALPHA) {
            write_u8(out, encode_alpha(state.alpha));
        }
    }

    fn decode_baseline(reader: Reader, version_2: bool) -> Result<EntityState, NetError> {
        let bits = match version_2 {
            true => BaselineFlags::from_bits_retain(reader.read_u8()?),
            false => BaselineFlags::empty(),
        };

        let read_id = |reader: Reader, flag| -> Result<u32, NetError> {
            Ok(match bits.contains(flag) {
                true => reader.read_u16::<LittleEndian>()? as u32,
                false => reader.read_u8()? as u32,
            })
        };

        let model_id = read_id(reader, BaselineFlags::LARGE_MODEL)?;
        let frame_id = read_id(reader, BaselineFlags::LARGE_FRAME)?;
        let colormap = reader.read_u8()? as u32;
        let skin_id = reader.read_u8()? as u32;

        let mut origin = Vec3::ZERO;
        let mut angles = Vec3::ZERO;
        for i in 0..3 {
            origin[i] = read_coord::<V>(reader)?;
            angles[i] = read_angle::<V>(reader)?;
        }

        let alpha = match bits.contains(BaselineFlags::ALPHA) {
            true => decode_alpha(reader.read_u8()?),
            false => DEFAULT_ALPHA,
        };
        let scale = match bits.contains(BaselineFlags::SCALE) {
            true => decode_scale(reader.read_u8()?),
            false => DEFAULT_SCALE,
        };

        Ok(EntityState {
            origin,
            angles,
            model_id,
            frame_id,
            colormap,
            skin_id,
            effects: EntityEffects::empty(),
            alpha,
            scale,
        })
    }

    fn encode_update(update: &EntityUpdate, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        type F = UpdateFlags;

        let EntityUpdate {
            ent_id,
            model_id,
            frame_id,
            colormap,
            skin_id,
            effects,
            origin_x,
            pitch,
            origin_y,
            yaw,
            origin_z,
            roll,
            alpha,
            scale: _,
            lerp_finish,
            no_lerp,
        } = *update;

        let ent_id = Self::u16(ent_id, "an entity number above 65535")?;

        let mut flags = F::empty();
        flags.set(F::LONG_ENTITY, ent_id > u8::MAX as u16);
        flags.set(F::MODEL, model_id.is_some());
        flags.set(F::FRAME, frame_id.is_some());
        flags.set(F::COLORMAP, colormap.is_some());
        flags.set(F::SKIN, skin_id.is_some());
        flags.set(F::EFFECTS, effects.is_some());
        flags.set(F::ORIGIN_X, origin_x.is_some());
        flags.set(F::PITCH, pitch.is_some());
        flags.set(F::ORIGIN_Y, origin_y.is_some());
        flags.set(F::YAW, yaw.is_some());
        flags.set(F::ORIGIN_Z, origin_z.is_some());
        flags.set(F::ROLL, roll.is_some());
        flags.set(F::NO_LERP, no_lerp);

        if let Some(model_id) = model_id
            && model_id > u8::MAX as u32
        {
            // QuakeSpasm doesn't send entities with large models under NetQuake at all.
            if !V::FITZQUAKE {
                return Err(Self::unrepresentable("a model index above 255"));
            }
            Self::u16(model_id, "a model index above 65535")?;
            flags |= F::MODEL2;
        }

        if V::FITZQUAKE {
            flags.set(F::FRAME2, frame_id.is_some_and(|f| f > u8::MAX as u32));
            flags.set(F::ALPHA, alpha.is_some());
            flags.set(F::LERP_FINISH, lerp_finish.is_some());
            // `U_SCALE` is a QuakeSpasm extension, which FitzQuake clients can't decode.

            flags.set(F::EXTEND2, flags.bits() & 0xFF00_0000 != 0);
            flags.set(F::EXTEND1, flags.bits() & 0x00FF_0000 != 0);
        }

        flags.set(F::MORE_BITS, flags.bits() & !0xFF != 0);

        let bits = flags.bits();
        write_u8(out, bits as u8 | FAST_UPDATE_FLAG);
        if flags.contains(F::MORE_BITS) {
            write_u8(out, (bits >> 8) as u8);
        }
        if flags.contains(F::EXTEND1) {
            write_u8(out, (bits >> 16) as u8);
        }
        if flags.contains(F::EXTEND2) {
            write_u8(out, (bits >> 24) as u8);
        }

        if flags.contains(F::LONG_ENTITY) {
            write_u16(out, ent_id);
        } else {
            write_u8(out, ent_id as u8);
        }

        for v in [model_id, frame_id, colormap, skin_id].into_iter().flatten() {
            write_u8(out, low_byte(v));
        }
        if let Some(effects) = effects {
            write_u8(out, effects.bits());
        }

        let coord = |out: &mut Vec<u8>, v: Option<f32>| v.map(|v| write_coord::<V>(out, v));
        let angle = |out: &mut Vec<u8>, v: Option<f32>| v.map(|v| write_angle::<V>(out, v));
        coord(out, origin_x);
        angle(out, pitch);
        coord(out, origin_y);
        angle(out, yaw);
        coord(out, origin_z);
        angle(out, roll);

        if flags.contains(F::ALPHA) {
            write_u8(out, alpha.map(encode_alpha).unwrap_or_default());
        }
        if flags.contains(F::FRAME2) {
            write_u8(out, low_byte(frame_id.unwrap_or_default() >> 8));
        }
        if flags.contains(F::MODEL2) {
            write_u8(out, low_byte(model_id.unwrap_or_default() >> 8));
        }
        if flags.contains(F::LERP_FINISH) {
            write_u8(out, unit_to_byte(lerp_finish.unwrap_or_default()));
        }

        Ok(())
    }

    fn decode_update(reader: Reader) -> Result<EntityUpdate, NetError> {
        type F = UpdateFlags;

        let mut bits = (reader.read_u8()? & !FAST_UPDATE_FLAG) as u32;
        if F::from_bits_retain(bits).contains(F::MORE_BITS) {
            bits |= (reader.read_u8()? as u32) << 8;
        }
        if V::FITZQUAKE {
            if F::from_bits_retain(bits).contains(F::EXTEND1) {
                bits |= (reader.read_u8()? as u32) << 16;
            }
            if F::from_bits_retain(bits).contains(F::EXTEND2) {
                bits |= (reader.read_u8()? as u32) << 24;
            }
        }
        // Under NetQuake, bit 15 is Nehahra's `U_TRANS`, which we ignore.
        let flags = F::from_bits_retain(bits);

        let ent_id = match flags.contains(F::LONG_ENTITY) {
            true => reader.read_u16::<LittleEndian>()? as u32,
            false => reader.read_u8()? as u32,
        };

        let byte_if = |reader: Reader, flag: F| -> Result<Option<u32>, NetError> {
            Ok(match flags.contains(flag) {
                true => Some(reader.read_u8()? as u32),
                false => None,
            })
        };

        let mut model_id = byte_if(reader, F::MODEL)?;
        let mut frame_id = byte_if(reader, F::FRAME)?;
        let colormap = byte_if(reader, F::COLORMAP)?;
        let skin_id = byte_if(reader, F::SKIN)?;
        let effects = match byte_if(reader, F::EFFECTS)? {
            Some(bits) => match EntityEffects::from_bits(bits as u8) {
                Some(effects) => Some(effects),
                None => return invalid("EntityEffects", bits),
            },
            None => None,
        };

        let coord = |reader: Reader, flag: F| -> Result<Option<f32>, NetError> {
            Ok(if flags.contains(flag) { Some(read_coord::<V>(reader)?) } else { None })
        };
        let angle = |reader: Reader, flag: F| -> Result<Option<f32>, NetError> {
            Ok(if flags.contains(flag) { Some(read_angle::<V>(reader)?) } else { None })
        };

        let origin_x = coord(reader, F::ORIGIN_X)?;
        let pitch = angle(reader, F::PITCH)?;
        let origin_y = coord(reader, F::ORIGIN_Y)?;
        let yaw = angle(reader, F::YAW)?;
        let origin_z = coord(reader, F::ORIGIN_Z)?;
        let roll = angle(reader, F::ROLL)?;

        let (mut alpha, mut scale, mut lerp_finish) = (None, None, None);
        if V::FITZQUAKE {
            if flags.contains(F::ALPHA) {
                alpha = Some(decode_alpha(reader.read_u8()?));
            }
            if flags.contains(F::SCALE) {
                scale = Some(decode_scale(reader.read_u8()?));
            }
            if flags.contains(F::FRAME2) {
                let high = (reader.read_u8()? as u32) << 8;
                frame_id = Some(frame_id.unwrap_or_default() & 0xFF | high);
            }
            if flags.contains(F::MODEL2) {
                let high = (reader.read_u8()? as u32) << 8;
                model_id = Some(model_id.unwrap_or_default() & 0xFF | high);
            }
            if flags.contains(F::LERP_FINISH) {
                lerp_finish = Some(byte_to_unit(reader.read_u8()?));
            }
        }

        Ok(EntityUpdate {
            ent_id,
            model_id,
            frame_id,
            colormap,
            skin_id,
            effects,
            origin_x,
            pitch,
            origin_y,
            yaw,
            origin_z,
            roll,
            alpha,
            scale,
            lerp_finish,
            no_lerp: flags.contains(F::NO_LERP),
        })
    }

    fn encode_temp_entity(temp_entity: &TempEntity, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        use TempEntityCode as Code;

        match *temp_entity {
            TempEntity::Point { kind, origin } => {
                use PointEntityKind as Pk;
                let code = match kind {
                    Pk::Spike => Code::Spike,
                    Pk::SuperSpike => Code::SuperSpike,
                    Pk::Gunshot => Code::Gunshot,
                    Pk::Explosion => Code::Explosion,
                    Pk::TarExplosion => Code::TarExplosion,
                    Pk::WizSpike => Code::WizSpike,
                    Pk::KnightSpike => Code::KnightSpike,
                    Pk::LavaSplash => Code::LavaSplash,
                    Pk::Teleport => Code::Teleport,
                    Pk::ColorExplosion { .. } => Code::ColorExplosion,
                };

                write_u8(out, code as u8);
                write_coord_vector3::<V>(out, origin);

                // `TE_EXPLOSION2`: the colours come after the origin.
                if let Pk::ColorExplosion { color_start, color_len } = kind {
                    write_u8(out, low_byte(color_start));
                    write_u8(out, low_byte(color_len));
                }
            }

            TempEntity::Beam { kind, entity_id, start, end } => {
                let code = match kind {
                    BeamEntityKind::Lightning { model_id: 1 } => Code::Lightning1,
                    BeamEntityKind::Lightning { model_id: 2 } => Code::Lightning2,
                    BeamEntityKind::Lightning { model_id: 3 } => Code::Lightning3,
                    BeamEntityKind::Lightning { .. } => {
                        return Err(Self::unrepresentable("lightning other than 1, 2 or 3"));
                    }
                    BeamEntityKind::Grapple => Code::Grapple,
                };
                let entity_id = i16::try_from(entity_id)
                    .map_err(|_| Self::unrepresentable("a beam entity above 32767"))?;

                write_u8(out, code as u8);
                write_i16(out, entity_id);
                write_coord_vector3::<V>(out, start);
                write_coord_vector3::<V>(out, end);
            }
        }

        Ok(())
    }

    fn decode_temp_entity(reader: Reader) -> Result<TempEntity, NetError> {
        use TempEntity::*;
        use TempEntityCode as Code;

        let code_byte = reader.read_u8()?;
        let Some(code) = Code::from_u8(code_byte) else {
            return invalid("temp entity code", code_byte);
        };

        let point = |reader: Reader, kind| -> Result<TempEntity, NetError> {
            Ok(Point { kind, origin: read_coord_vector3::<V>(reader)? })
        };
        let beam = |reader: Reader, kind| -> Result<TempEntity, NetError> {
            Ok(Beam {
                kind,
                entity_id: reader.read_i16::<LittleEndian>()? as i32,
                start: read_coord_vector3::<V>(reader)?,
                end: read_coord_vector3::<V>(reader)?,
            })
        };

        Ok(match code {
            Code::Spike => point(reader, PointEntityKind::Spike)?,
            Code::SuperSpike => point(reader, PointEntityKind::SuperSpike)?,
            Code::Gunshot => point(reader, PointEntityKind::Gunshot)?,
            Code::Explosion => point(reader, PointEntityKind::Explosion)?,
            Code::TarExplosion => point(reader, PointEntityKind::TarExplosion)?,
            Code::WizSpike => point(reader, PointEntityKind::WizSpike)?,
            Code::KnightSpike => point(reader, PointEntityKind::KnightSpike)?,
            Code::LavaSplash => point(reader, PointEntityKind::LavaSplash)?,
            Code::Teleport => point(reader, PointEntityKind::Teleport)?,
            Code::ColorExplosion => {
                let origin = read_coord_vector3::<V>(reader)?;
                let color_start = reader.read_u8()? as u32;
                let color_len = reader.read_u8()? as u32;

                Point { origin, kind: PointEntityKind::ColorExplosion { color_start, color_len } }
            }
            Code::Lightning1 => beam(reader, BeamEntityKind::Lightning { model_id: 1 })?,
            Code::Lightning2 => beam(reader, BeamEntityKind::Lightning { model_id: 2 })?,
            Code::Lightning3 => beam(reader, BeamEntityKind::Lightning { model_id: 3 })?,
            Code::Grapple => beam(reader, BeamEntityKind::Grapple)?,
        })
    }
}

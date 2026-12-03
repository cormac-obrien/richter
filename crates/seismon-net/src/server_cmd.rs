//! Server-to-client messages.
//!
//! [`ServerCmd`] is protocol-independent: it's the union of what every supported protocol can
//! express, with every integer widened to 32 bits. Encoding to and decoding from a particular
//! wire format is the job of a [`NetProtocol`].

use bevy_ecs::prelude::Message;
use bevy_math::Vec3;
use num_derive::FromPrimitive;
use seismon_utils::{QAngles, QString};

use super::*;

#[derive(Default, Copy, Clone, Ord, Debug, Eq, FromPrimitive, PartialOrd, PartialEq, Hash)]
pub enum SignOnStage {
    #[default]
    Not = 0,
    Prespawn = 1,
    ClientInfo = 2,
    Begin = 3,
    Done = 4,
}

#[derive(Copy, Clone, Debug, Eq, FromPrimitive, PartialEq)]
pub enum GameType {
    CoOp = 0,
    Deathmatch = 1,
}

#[derive(Message, Clone, Debug, PartialEq)]
pub enum ServerCmd {
    Bad,
    NoOp,
    Disconnect,
    UpdateStat {
        stat: ClientStat,
        value: i32,
    },
    /// The server's protocol version. Decoders consume this to switch protocol.
    Version {
        version: i32,
    },
    SetView {
        ent_id: u32,
    },
    Sound {
        volume: Option<u32>,
        attenuation: Option<f32>,
        entity_id: u32,
        channel: i32,
        sound_id: u32,
        position: Vec3,
    },
    Time {
        time: f32,
    },
    Print {
        text: QString,
    },
    /// Send a command to a client's console.
    StuffText {
        /// The text to write to the console.
        text: QString,
    },
    /// Set the player's angle directly.
    SetAngle {
        angles: QAngles,
    },
    /// Information about the level. The protocol version isn't included: encoders write their
    /// own, and decoders use it to choose how to decode the rest of the stream.
    ServerInfo {
        max_clients: u32,
        game_type: GameType,
        message: QString,
        model_precache: Vec<String>,
        sound_precache: Vec<String>,
    },
    LightStyle {
        id: u32,
        value: QString,
    },
    UpdateName {
        player_id: u32,
        new_name: QString,
    },
    UpdateFrags {
        player_id: u32,
        new_frags: i32,
    },
    PlayerData(PlayerData),
    StopSound {
        entity_id: u32,
        channel: i32,
    },
    UpdateColors {
        player_id: u32,
        new_colors: PlayerColor,
    },
    Particle {
        origin: Vec3,
        direction: Vec3,
        count: u32,
        color: u32,
    },
    Damage {
        armor: u32,
        blood: u32,
        source: Vec3,
    },
    /// A static entity. Its `effects` aren't sent.
    SpawnStatic {
        state: EntityState,
    },
    // SpawnBinary, // unused
    /// An entity's baseline. Its `effects` aren't sent.
    SpawnBaseline {
        ent_id: u32,
        state: EntityState,
    },
    TempEntity {
        temp_entity: TempEntity,
    },
    SetPause {
        paused: bool,
    },
    SignOnStage {
        stage: SignOnStage,
    },
    CenterPrint {
        text: QString,
    },
    KilledMonster,
    FoundSecret,
    StaticSound {
        origin: Vec3,
        sound_id: u32,
        volume: u32,
        attenuation: u32,
    },
    Intermission,
    Finale {
        text: QString,
    },
    CdTrack {
        track: u32,
        loop_: u32,
    },
    SellScreen,
    Cutscene {
        text: QString,
    },
    /// Load a skybox, e.g. `"mysky"` for `gfx/env/mysky{rt,bk,lf,ft,up,dn}`.
    Skybox {
        name: QString,
    },
    /// Flash the screen, as the `bf` command does.
    BonusFlash,
    /// Change the fog.
    Fog {
        /// Fog density.
        density: f32,
        /// RGB, each from 0 to 1.
        color: [f32; 3],
        /// Seconds to fade from the current fog to this one.
        time: f32,
    },
    FastUpdate(EntityUpdate),
}

impl ServerCmd {
    /// If the command refers to an entity, return it.
    pub fn entity(&self) -> Option<u32> {
        match self {
            ServerCmd::SpawnBaseline { ent_id, .. }
            | ServerCmd::FastUpdate(EntityUpdate { ent_id, .. }) => Some(*ent_id),
            ServerCmd::Bad
            | ServerCmd::NoOp
            | ServerCmd::Disconnect
            | ServerCmd::UpdateStat { .. }
            | ServerCmd::Version { .. }
            | ServerCmd::SetView { .. }
            | ServerCmd::Sound { .. }
            | ServerCmd::Time { .. }
            | ServerCmd::Print { .. }
            | ServerCmd::StuffText { .. }
            | ServerCmd::SetAngle { .. }
            | ServerCmd::ServerInfo { .. }
            | ServerCmd::LightStyle { .. }
            | ServerCmd::UpdateName { .. }
            | ServerCmd::UpdateFrags { .. }
            | ServerCmd::PlayerData(_)
            | ServerCmd::StopSound { .. }
            | ServerCmd::UpdateColors { .. }
            | ServerCmd::Particle { .. }
            | ServerCmd::Damage { .. }
            | ServerCmd::SpawnStatic { .. }
            | ServerCmd::TempEntity { .. }
            | ServerCmd::SetPause { .. }
            | ServerCmd::SignOnStage { .. }
            | ServerCmd::CenterPrint { .. }
            | ServerCmd::KilledMonster
            | ServerCmd::FoundSecret
            | ServerCmd::StaticSound { .. }
            | ServerCmd::Intermission
            | ServerCmd::Finale { .. }
            | ServerCmd::CdTrack { .. }
            | ServerCmd::SellScreen
            | ServerCmd::Cutscene { .. }
            | ServerCmd::Skybox { .. }
            | ServerCmd::BonusFlash
            | ServerCmd::Fog { .. } => None,
        }
    }
}

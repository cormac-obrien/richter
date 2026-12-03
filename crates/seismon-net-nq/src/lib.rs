//! The NetQuake network protocol (15) and its derivatives (FitzQuake, 666; RMQ, 999), plus
//! `QSocket`, the
//! reliable/unreliable message channel that they use over UDP.
//!
//! The protocols share one codec, monomorphised for each [`NqVariant`].

pub mod connect;

mod client;
mod codec;
mod consts;
mod flags;
mod server;
mod socket;

use std::{fmt, marker::PhantomData};

use bevy_app::{App, Plugin};
use seismon_net::{
    ClientCmd, Decoded, EncodeError, NetError, NetProtocol, NetProtocols, ProtocolLimits, ServerCmd,
};

use self::codec::{AngleEncoding, CoordEncoding};
pub use self::{consts::GAME_NAME, socket::*};

mod sealed {
    use crate::codec::{AngleEncoding, CoordEncoding};

    /// The parts of [`NqVariant`](super::NqVariant) that are private to this crate.
    pub trait Sealed {
        /// The encoding of coordinates.
        const COORD: CoordEncoding;
        /// The encoding of angles, except in `clc_move`.
        const ANGLE: AngleEncoding;
        /// The encoding of angles in `clc_move`.
        const MOVE_ANGLE: AngleEncoding;
    }
}

/// A protocol in the NetQuake family. Sealed: the variants are [`V15`], [`V666`] and [`V999`].
pub trait NqVariant: sealed::Sealed + Send + Sync + 'static {
    /// See [`NetProtocol::id`].
    const ID: &'static str;
    /// The protocol version, as sent in `svc_serverinfo`.
    const VERSION: i32;
    /// Whether FitzQuake's extensions are available: extended entity and client data bits,
    /// `svc_spawnbaseline2` and friends, large sound and entity indices, `svc_fog`, `svc_skybox`
    /// and `svc_bf`, and 16-bit angles in `clc_move`.
    const FITZQUAKE: bool;
    /// The protocol flags sent in `svc_serverinfo`, if this protocol has them.
    const PROTOCOL_FLAGS: Option<u32>;
    const LIMITS: ProtocolLimits;
}

/// NetQuake, protocol 15.
pub struct V15;
/// FitzQuake, protocol 666.
pub struct V666;
/// Remake Quake, protocol 999, with QuakeSpasm's protocol flags (`PRFL_INT32COORD | PRFL_SHORTANGLE`).
pub struct V999;

impl sealed::Sealed for V15 {
    const COORD: CoordEncoding = CoordEncoding::Short;
    const ANGLE: AngleEncoding = AngleEncoding::Byte;
    const MOVE_ANGLE: AngleEncoding = AngleEncoding::Byte;
}

impl sealed::Sealed for V666 {
    const COORD: CoordEncoding = CoordEncoding::Short;
    const ANGLE: AngleEncoding = AngleEncoding::Byte;
    const MOVE_ANGLE: AngleEncoding = AngleEncoding::Short;
}

impl sealed::Sealed for V999 {
    // `PRFL_INT32COORD`
    const COORD: CoordEncoding = CoordEncoding::Int32;
    // `PRFL_SHORTANGLE`
    const ANGLE: AngleEncoding = AngleEncoding::Short;
    const MOVE_ANGLE: AngleEncoding = AngleEncoding::Short;
}

impl NqVariant for V15 {
    const ID: &'static str = "15";
    const VERSION: i32 = 15;
    const FITZQUAKE: bool = false;
    const PROTOCOL_FLAGS: Option<u32> = None;
    const LIMITS: ProtocolLimits = ProtocolLimits {
        max_models: 256,
        max_sounds: 256,
        // Sounds are sent with 13-bit entity numbers.
        max_edicts: 8192,
        max_frame: u8::MAX as u32,
        max_lightstyles: 256,
        max_reliable: 8000,
        max_datagram: 1024,
        max_signon: 8000,
    };
}

impl NqVariant for V666 {
    const ID: &'static str = "666";
    const VERSION: i32 = 666;
    const FITZQUAKE: bool = true;
    const PROTOCOL_FLAGS: Option<u32> = None;
    // As QuakeSpasm.
    const LIMITS: ProtocolLimits = ProtocolLimits {
        max_models: 4096,
        max_sounds: 2048,
        max_edicts: 32000,
        max_frame: u16::MAX as u32,
        max_lightstyles: 256,
        max_reliable: 64000,
        max_datagram: 1400,
        max_signon: 64000,
    };
}

impl NqVariant for V999 {
    const ID: &'static str = "999";
    const VERSION: i32 = 999;
    const FITZQUAKE: bool = true;
    const PROTOCOL_FLAGS: Option<u32> = Some(flags::QS_PROTOCOL_FLAGS.bits());
    const LIMITS: ProtocolLimits = V666::LIMITS;
}

/// A protocol in the NetQuake family.
pub struct Nq<V>(PhantomData<fn() -> V>);

impl<V> fmt::Debug for Nq<V>
where
    V: NqVariant,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Nq({})", V::ID)
    }
}

/// NetQuake, protocol 15.
pub type NetQuake = Nq<V15>;
/// FitzQuake, protocol 666.
pub type FitzQuake = Nq<V666>;
/// Remake Quake, protocol 999.
pub type Rmq = Nq<V999>;

pub static NETQUAKE: NetQuake = Nq(PhantomData);
pub static FITZQUAKE: FitzQuake = Nq(PhantomData);
pub static RMQ: Rmq = Nq(PhantomData);

/// The protocol in the NetQuake family with the given version.
///
/// Protocol 999 is assumed to use QuakeSpasm's protocol flags, as `svc_version` doesn't send any.
pub fn protocol_for_version(version: i32) -> Option<&'static dyn NetProtocol> {
    match version {
        V15::VERSION => Some(&NETQUAKE),
        V666::VERSION => Some(&FITZQUAKE),
        V999::VERSION => Some(&RMQ),
        _ => None,
    }
}

impl<V> Nq<V>
where
    V: NqVariant,
{
    fn unrepresentable(what: &'static str) -> EncodeError {
        EncodeError::Unrepresentable { protocol: V::ID, what }
    }
}

impl<V> NetProtocol for Nq<V>
where
    V: NqVariant,
{
    fn id(&self) -> &'static str {
        V::ID
    }

    fn limits(&self) -> &ProtocolLimits {
        &V::LIMITS
    }

    fn encode_server_cmd(&self, cmd: &ServerCmd, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        let len = out.len();
        let result = Self::encode_server(cmd, out);
        if result.is_err() {
            out.truncate(len);
        }
        result
    }

    fn decode_server_cmd(&self, reader: &mut &[u8]) -> Result<Option<Decoded>, NetError> {
        Self::decode_server(reader)
    }

    fn encode_client_cmd(&self, cmd: &ClientCmd, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        let len = out.len();
        let result = Self::encode_client(cmd, out);
        if result.is_err() {
            out.truncate(len);
        }
        result
    }

    fn decode_client_cmd(&self, reader: &mut &[u8]) -> Result<Option<ClientCmd>, NetError> {
        Self::decode_client(reader)
    }

    fn write_coord(&self, out: &mut Vec<u8>, coord: f32) {
        V::COORD.write(out, coord);
    }

    fn write_angle(&self, out: &mut Vec<u8>, angle: f32) {
        V::ANGLE.write(out, angle);
    }

    fn write_entity(&self, out: &mut Vec<u8>, ent: u32) {
        // `PF_WriteEntity` writes a short, truncating.
        out.extend_from_slice(&(ent as u16).to_le_bytes());
    }
}

/// Registers the NetQuake-family protocols in [`NetProtocols`].
#[derive(Default)]
pub struct NqProtocolPlugin;

impl Plugin for NqProtocolPlugin {
    fn build(&self, app: &mut App) {
        let mut protocols = app.world_mut().get_resource_or_init::<NetProtocols>();
        protocols.register(&NETQUAKE);
        protocols.register(&FITZQUAKE);
        protocols.register(&RMQ);
    }

    fn is_unique(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;

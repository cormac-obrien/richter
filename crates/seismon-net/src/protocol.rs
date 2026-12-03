//! Pluggable wire protocols.

use std::fmt;

use bevy_ecs::prelude::Resource;
use std::collections::HashMap;

use super::*;

/// A wire protocol: how [`ServerCmd`]s and [`ClientCmd`]s are encoded as bytes, and the limits
/// that encoding imposes.
///
/// Protocols are stateless, and a protocol chosen at runtime (e.g. by the `sv_protocol` cvar)
/// is passed around as a `&'static dyn NetProtocol`.
pub trait NetProtocol: Send + Sync + fmt::Debug + 'static {
    /// The value of the `sv_protocol` cvar that selects this protocol, e.g. `"15"`.
    fn id(&self) -> &'static str;

    /// The limits that this protocol imposes on the server.
    fn limits(&self) -> &ProtocolLimits;

    /// Appends `cmd` to `out`.
    ///
    /// If `cmd` can't be represented by this protocol, returns
    /// [`EncodeError::Unrepresentable`] and leaves `out` unchanged.
    fn encode_server_cmd(&self, cmd: &ServerCmd, out: &mut Vec<u8>) -> Result<(), EncodeError>;

    /// Decodes the next command from `reader`, returning `None` if `reader` is empty.
    fn decode_server_cmd(&self, reader: &mut &[u8]) -> Result<Option<Decoded>, NetError>;

    /// As [`NetProtocol::encode_server_cmd`], for client commands.
    fn encode_client_cmd(&self, cmd: &ClientCmd, out: &mut Vec<u8>) -> Result<(), EncodeError>;

    /// As [`NetProtocol::decode_server_cmd`], for client commands.
    fn decode_client_cmd(&self, reader: &mut &[u8]) -> Result<Option<ClientCmd>, NetError>;

    /// The encoding of QuakeC's `WriteCoord`.
    fn write_coord(&self, out: &mut Vec<u8>, coord: f32);

    /// The encoding of QuakeC's `WriteAngle`.
    fn write_angle(&self, out: &mut Vec<u8>, angle: f32);

    /// The encoding of QuakeC's `WriteEntity`.
    fn write_entity(&self, out: &mut Vec<u8>, ent: u32);
}

impl dyn NetProtocol {
    /// Whether `self` and `other` are the same protocol.
    pub fn is(&self, other: &dyn NetProtocol) -> bool {
        self.id() == other.id()
    }
}

/// A decoded [`ServerCmd`].
#[derive(Debug)]
pub struct Decoded {
    pub cmd: ServerCmd,
    /// The protocol that the rest of the stream uses, if this command changes it.
    ///
    /// For example, NetQuake's `svc_serverinfo` holds the protocol version, which may be another
    /// protocol in the NetQuake family.
    pub switch_to: Option<&'static dyn NetProtocol>,
}

impl From<ServerCmd> for Decoded {
    fn from(cmd: ServerCmd) -> Self {
        Self { cmd, switch_to: None }
    }
}

/// Decodes a stream of [`ServerCmd`]s, following any changes of protocol.
#[derive(Debug, Clone, Copy)]
pub struct ServerCmdDecoder {
    protocol: &'static dyn NetProtocol,
}

impl ServerCmdDecoder {
    pub fn new(protocol: &'static dyn NetProtocol) -> Self {
        Self { protocol }
    }

    /// The protocol that the next command will be decoded with.
    pub fn protocol(&self) -> &'static dyn NetProtocol {
        self.protocol
    }

    pub fn set_protocol(&mut self, protocol: &'static dyn NetProtocol) {
        self.protocol = protocol;
    }

    /// Decodes the next command from `reader`, returning `None` if `reader` is empty.
    pub fn decode(&mut self, reader: &mut &[u8]) -> Result<Option<ServerCmd>, NetError> {
        let Some(Decoded { cmd, switch_to }) = self.protocol.decode_server_cmd(reader)? else {
            return Ok(None);
        };

        if let Some(protocol) = switch_to {
            self.protocol = protocol;
        }

        Ok(Some(cmd))
    }

    /// Decodes every command in `reader`.
    ///
    /// Stops at the first error, which is returned along with the commands decoded before it.
    pub fn decode_all(
        &mut self,
        mut reader: &[u8],
        out: &mut impl Extend<ServerCmd>,
    ) -> Result<(), NetError> {
        while let Some(cmd) = self.decode(&mut reader)? {
            out.extend([cmd]);
        }

        Ok(())
    }
}

/// The limits that a protocol imposes on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolLimits {
    /// The size of the model precache, including the null model at index 0.
    pub max_models: usize,
    /// The size of the sound precache, including the null sound at index 0.
    pub max_sounds: usize,
    /// The maximum number of edicts, including the world.
    pub max_edicts: usize,
    /// The highest frame number.
    pub max_frame: u32,
    /// The maximum number of lightstyles.
    pub max_lightstyles: usize,
    /// The maximum size of a reliable message, in bytes.
    pub max_reliable: usize,
    /// The maximum size of an unreliable message, in bytes.
    pub max_datagram: usize,
    /// The maximum size of the sign-on message, in bytes.
    pub max_signon: usize,
}

/// The protocols that the server can be asked to use, by [`NetProtocol::id`].
#[derive(Resource, Default, Debug)]
pub struct NetProtocols(HashMap<&'static str, &'static dyn NetProtocol>);

impl NetProtocols {
    pub fn register(&mut self, protocol: &'static dyn NetProtocol) {
        self.0.insert(protocol.id(), protocol);
    }

    pub fn get(&self, id: &str) -> Option<&'static dyn NetProtocol> {
        self.0.get(id).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &'static dyn NetProtocol> + '_ {
        self.0.values().copied()
    }
}

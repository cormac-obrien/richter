//! Messages between a client and a server, as passed over a transport.

use std::sync::Arc;

use bevy_ecs::prelude::Message;
use bevy_log::{error, warn_once};

use super::*;

#[derive(PartialEq, Eq, Copy, Clone, Hash, Default, Debug)]
pub enum MessageKind {
    #[default]
    Reliable,
    Unreliable,
}

/// A message from a server to a client.
#[derive(Clone, Message, Debug)]
pub struct ServerMessage {
    pub client_id: usize,
    pub kind: MessageKind,
    pub payload: ServerPayload,
}

/// The contents of a [`ServerMessage`].
#[derive(Clone, Debug)]
pub enum ServerPayload {
    /// The message as the server wrote it, for a receiver in the same process. No encoding needed.
    Structured { protocol: &'static dyn NetProtocol, buf: Arc<ServerMessageBuf> },
    /// The encoded message.
    Encoded(Arc<[u8]>),
}

impl ServerPayload {
    /// Creates a payload for `buf`, encoding it with `protocol` unless `skip_encoding` is set.
    pub fn new(
        protocol: &'static dyn NetProtocol,
        buf: ServerMessageBuf,
        skip_encoding: bool,
    ) -> Self {
        if skip_encoding {
            Self::Structured { protocol, buf: Arc::new(buf) }
        } else {
            Self::Encoded(buf.to_bytes(protocol).into())
        }
    }

    /// Decodes the commands in this payload.
    ///
    /// Structured payloads aren't encoded first, and set `decoder`'s protocol to their own. Errors
    /// are logged, and the rest of the malformed data is skipped.
    pub fn decode_into(&self, decoder: &mut ServerCmdDecoder, out: &mut impl Extend<ServerCmd>) {
        match self {
            Self::Structured { protocol, buf } => {
                decoder.set_protocol(*protocol);
                buf.decode_into(decoder, out);
            }
            Self::Encoded(bytes) => {
                if let Err(e) = decoder.decode_all(bytes, out) {
                    error!("Malformed server message: {e}");
                }
            }
        }
    }

    /// The commands in this payload, decoded with a new decoder for `protocol`.
    ///
    /// Mostly useful for tests.
    pub fn to_cmds(&self, protocol: &'static dyn NetProtocol) -> Vec<ServerCmd> {
        let mut out = Vec::new();
        self.decode_into(&mut ServerCmdDecoder::new(protocol), &mut out);
        out
    }
}

/// The [`ClientMessage::client_id`] (and server client slot) of a client in the same process as
/// its server, e.g. the local player of a listen server.
pub const LOCAL_CLIENT_ID: usize = 0;

/// A message from a client to a server.
#[derive(Clone, Message, Debug)]
pub struct ClientMessage {
    pub client_id: usize,
    pub kind: MessageKind,
    pub payload: ClientPayload,
}

/// The contents of a [`ClientMessage`].
#[derive(Clone, Debug)]
pub enum ClientPayload {
    /// The commands as the client wrote them, for a server in the same process.
    Structured(Arc<[ClientCmd]>),
    /// The encoded commands.
    Encoded(Arc<[u8]>),
}

impl Default for ClientPayload {
    fn default() -> Self {
        Self::Structured(Arc::new([]))
    }
}

impl ClientPayload {
    /// Decodes the commands in this payload with `protocol`.
    ///
    /// If `skip_encoding` isn't set, structured payloads are encoded and then decoded, as if they
    /// had been sent over the network. Commands that `protocol` can't represent are dropped, and
    /// decoding errors are logged and skip the rest of the payload.
    pub fn decode(&self, protocol: &dyn NetProtocol, skip_encoding: bool) -> Vec<ClientCmd> {
        let encoded;
        let mut bytes: &[u8] = match self {
            Self::Structured(cmds) if skip_encoding => return cmds.to_vec(),
            Self::Structured(cmds) => {
                let mut out = Vec::new();
                for cmd in cmds.iter() {
                    if let Err(e) = protocol.encode_client_cmd(cmd, &mut out) {
                        warn_once!("Dropping client command: {e}");
                    }
                }
                encoded = out;
                &encoded
            }
            Self::Encoded(bytes) => bytes,
        };

        let mut cmds = Vec::new();
        loop {
            match protocol.decode_client_cmd(&mut bytes) {
                Ok(Some(cmd)) => cmds.push(cmd),
                Ok(None) => break,
                Err(e) => {
                    error!("Malformed client message: {e}");
                    break;
                }
            }
        }

        cmds
    }
}

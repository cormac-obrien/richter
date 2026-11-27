//! Networking. The wire protocol lives in the [`seismon_net`] crate and is re-exported here;
//! this module adds the in-process message types used between the local client and server.

pub use seismon_net::*;

use std::sync::Arc;

use bevy::prelude::*;

#[derive(Clone, Message, Debug)]
pub struct ServerMessage {
    pub client_id: usize,
    pub packet: Arc<[u8]>,
}

#[derive(PartialEq, Eq, Copy, Clone, Hash, Default, Debug)]
pub enum MessageKind {
    #[default]
    Reliable,
    Unreliable,
}

#[derive(Message, Default, Clone, Debug)]
pub struct ClientMessage {
    pub client_id: usize,
    pub packet: Arc<[u8]>,
    pub kind: MessageKind,
}

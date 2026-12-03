//! Protocol-independent network messages, and the [`NetProtocol`] trait that wire protocols
//! implement to encode them.

mod buf;
mod client_cmd;
mod consts;
mod entity;
mod error;
mod flags;
mod message;
mod protocol;
mod server_cmd;
mod temp_entity;

pub use self::{
    buf::*, client_cmd::*, consts::*, entity::*, error::*, flags::*, message::*, protocol::*,
    server_cmd::*, temp_entity::*,
};

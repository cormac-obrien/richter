//! Client-to-server messages.
//!
//! Like [`ServerCmd`], [`ClientCmd`] is protocol-independent. See [`NetProtocol`].

use std::time::Duration;

use beef::Cow;
use seismon_utils::QAngles;

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub enum ClientCmd {
    Bad,
    NoOp,
    Disconnect,
    Move {
        delta_time: Duration,
        angles: QAngles,
        fwd_move: i32,
        side_move: i32,
        up_move: i32,
        button_flags: ButtonFlags,
        impulse: u32,
    },
    StringCmd {
        cmd: Cow<'static, str>,
    },
}

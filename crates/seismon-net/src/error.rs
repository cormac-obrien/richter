//! Network errors.

use snafu::{Backtrace, prelude::*};

#[derive(Snafu, Debug)]
pub enum NetError {
    #[snafu(context(false))]
    Io { source: ::std::io::Error, backtrace: Backtrace },
    #[snafu(display("Invalid data: {msg}"))]
    InvalidData { msg: String, backtrace: Backtrace },
    #[snafu(display("Unrecognized protocol version {version}"))]
    UnrecognizedProtocol { version: i32, backtrace: Backtrace },
    #[snafu(display("Unsupported flags {flags:#x} for protocol {version}"))]
    UnsupportedProtocolFlags { version: i32, flags: u32, backtrace: Backtrace },
    #[snafu(display("{msg}"))]
    Other { msg: String, backtrace: Backtrace },
}

impl NetError {
    pub fn with_msg<S>(msg: S) -> Self
    where
        S: Into<String>,
    {
        NetError::Other { msg: msg.into(), backtrace: Backtrace::capture() }
    }

    pub fn invalid_data<S>(msg: S) -> Self
    where
        S: Into<String>,
    {
        NetError::InvalidData { msg: msg.into(), backtrace: Backtrace::capture() }
    }
}

/// A command can't be encoded by a protocol.
#[derive(Snafu, Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// The command (or one of its values) can't be represented by the protocol, e.g. a sound index
    /// above 255 in NetQuake. The command should be dropped.
    #[snafu(display("{protocol} can't represent {what}"))]
    Unrepresentable { protocol: &'static str, what: &'static str },
}

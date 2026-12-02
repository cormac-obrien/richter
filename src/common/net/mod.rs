//! Networking. The protocol-independent messages live in [`seismon_net`], and the NetQuake-family
//! wire protocols in [`seismon_net_nq`]; both are re-exported here.

pub use seismon_net::*;
pub use seismon_net_nq::{
    BlockingMode, FITZQUAKE, FitzQuake, GAME_NAME, NETQUAKE, NetQuake, NqProtocolPlugin, QSocket,
    RMQ, Rmq, connect, protocol_for_version,
};

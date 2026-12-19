// SPDX-License-Identifier: MIT
// Copyright 2021 Protocol Labs.
// Copyright 2020 Parity Technologies (UK) Ltd.
// Copyright (C) 2026 WittyWilla and contributors (changes)

//! The relay half of libp2p's circuit relay v2.
//!
//! Derived from `libp2p-relay` 0.22.0 (MIT, the rust-libp2p contributors),
//! which has no hook for who may hold a place, who may reach whom, how fast a
//! circuit may run, or what is counted. This copy keeps the wire protocol
//! as it was and adds exactly those: an [`Acl`](crate::registry::Acl) asked
//! before a place or a circuit is granted, writes paced per circuit and in all
//! (`pace`), and counts for the metrics. The client half is not needed here.

pub mod behaviour;
mod copy_future;
mod handler;
mod multiaddr_ext;
pub mod pace;
mod protocol;

pub(crate) mod proto {
    #![allow(unreachable_pub, clippy::all)]
    include!("generated/mod.rs");
    pub use self::message_v2_pb::stop_message::Type as StopMessageType;
    pub(crate) use self::message_v2_pb::{
        HopMessage, Limit, Peer, Reservation, Status, StopMessage,
        hop_message::Type as HopMessageType,
    };
}

pub use behaviour::{Behaviour, CircuitId, Config, Event, Limits, Status, StatusCode};
pub use protocol::{HOP_PROTOCOL_NAME, STOP_PROTOCOL_NAME};

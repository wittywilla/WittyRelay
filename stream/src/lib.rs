// SPDX-License-Identifier: MIT
// Copyright Protocol Labs and the rust-libp2p contributors, WittyWilla and contributors

#![doc = include_str!("../README.md")]

mod behaviour;
mod control;
mod handler;
mod shared;
mod stream;
mod upgrade;

pub use behaviour::{AlreadyRegistered, Behaviour};
pub use control::{Control, IncomingStreams, OpenStreamError};
pub use stream::Stream;

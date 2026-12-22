// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay at one moment, for its admin page: counts and the relay's own
//! public facts, never what it carries, who registered, or keys.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::SystemTime;

use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha2::Sha256;

use crate::health::{ConnUse, NetworkUse};
use crate::protocol::{Health, Offer};
use crate::util::{fill_random, hex};

#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub version: String,
    /// The relay's own ID: public, servers pin it.
    pub id: String,
    pub ready: bool,
    pub started: SystemTime,
    pub addrs: Vec<String>,
    pub port: i64,
    pub offer: Offer,
    pub servers: i64,
    pub reservations: i64,
    pub circuits: i64,
    pub circuits_total: i64,
    pub bytes_total: i64,
    pub registrations: i64,
    pub refused: BTreeMap<String, i64>,
    pub registered: Vec<Registered>,
    /// Servers the operator stopped serving, by the same short IDs.
    pub blocked: Vec<String>,
    pub health: Health,
    pub conns: ConnUse,
    pub networks: NetworkUse,
    /// Bandwidth now, bits a second, both ways.
    pub bps: i64,
}

/// One registered server as the admin page shows it: a short ID that means
/// nothing outside this run of the relay, and how many devices it listed.
#[derive(Clone, Debug, Serialize)]
pub struct Registered {
    pub id: String,
    pub devices: i64,
    pub until: SystemTime,
    /// Bytes carried to and from it since it first used a circuit.
    pub bytes: i64,
    /// Circuits open to it now.
    pub circuits: i64,
    pub last_refusal: Option<Refusal>,
}

/// Why someone was last refused a way to a server, and when.
#[derive(Clone, Debug, Serialize)]
pub struct Refusal {
    pub reason: String,
    pub at: SystemTime,
}

fn salt() -> &'static [u8; 32] {
    static SALT: OnceLock<[u8; 32]> = OnceLock::new();
    SALT.get_or_init(|| {
        let mut b = [0u8; 32];
        fill_random(&mut b);
        b
    })
}

/// A fresh one every run, so short IDs can't be matched to a server's peer ID
/// or followed from one run to the next.
pub fn anon_id(s: &str) -> String {
    let mut h = <Hmac<Sha256> as KeyInit>::new_from_slice(salt()).expect("any key length");
    h.update(s.as_bytes());
    let out = h.finalize().into_bytes();
    format!("srv-{}", hex(&out[..3]))
}

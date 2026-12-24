// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A relay made up for the admin page's tests and its browser test: numbers
//! that move, and no network.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::health::{ConnUse, NetworkUse};
use crate::protocol::{Health, Offer};
use crate::snapshot::{Refusal, Registered, Snapshot};
use crate::util::{Clock, since, system_clock};

use super::Source;

struct State {
    last: Option<SystemTime>,
    bytes: f64,
    opened: i64,
}

pub struct Fake {
    start: SystemTime,
    st: Mutex<State>,
    pub offer: Offer,
    pub refused: BTreeMap<String, i64>,
    pub now: Clock,
    blocked: Mutex<Vec<String>>,
}

impl Fake {
    /// A relay that has been up a while, carrying a few servers' streams.
    pub fn new(cfg: &Config) -> Fake {
        Fake::with_clock(cfg, system_clock())
    }

    pub fn with_clock(cfg: &Config, now: Clock) -> Fake {
        let t = SystemTime::now();
        Fake {
            start: t - Duration::from_secs(3 * 24 * 3600 + 4 * 3600 + 12 * 60),
            st: Mutex::new(State {
                last: None,
                bytes: (412u64 << 30) as f64,
                opened: 1843,
            }),
            offer: crate::service::offer_of(cfg),
            refused: [
                ("key", 12),
                ("busy", 4),
                ("connect", 3),
                ("circuit-denied", 3),
                ("circuit-limit", 1),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
            now,
            blocked: Mutex::new(vec![]),
        }
    }
}

impl Source for Fake {
    fn block(&self, id: &str, block: bool) -> Result<(), String> {
        let mut b = self.blocked.lock().unwrap();
        if block {
            if !id.starts_with("srv-") || b.iter().any(|x| x == id) {
                return Err("no such server".into());
            }
            b.push(id.into());
        } else {
            let before = b.len();
            b.retain(|x| x != id);
            if b.len() == before {
                return Err("no such server".into());
            }
        }
        Ok(())
    }

    fn codes(&self) -> Vec<crate::codes::Listed> {
        vec![crate::codes::Listed {
            id: "bcdf".into(),
            name: "Grandma".into(),
            made: 0,
            most: 5,
            servers: 2,
        }]
    }

    fn code(&self, _id: &str) -> Result<String, String> {
        let place = crate::code::Place::read("relay.example.com").ok_or("no place")?;
        let code = crate::code::RelayCode {
            relay: [7; 32],
            key: [1; 16],
            port: 443,
            places: vec![place],
        };
        Ok(code.text())
    }

    /// Moves the numbers on as time passes: about 18 Mbit/s, rising and
    /// falling, and a device connection every few seconds.
    fn snapshot(&self) -> Snapshot {
        let mut st = self.st.lock().unwrap();
        let now = (self.now)();
        let mut dt = 0.0;
        if let Some(l) = st.last
            && now > l
        {
            dt = since(now, l);
        }
        st.last = Some(now);
        let t = now
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as f64)
            .unwrap_or(0.0);
        let bps = 18e6 + 9e6 * (t / 40.0).sin() + 4e6 * (t / 7.0).sin();
        st.bytes += bps / 8.0 * dt;
        st.opened += (dt / 4.0) as i64;
        let m = |s: u64| now + Duration::from_secs(s * 60);
        let blocked = self.blocked.lock().unwrap().clone();
        let reg: Vec<Registered> = [
            ("srv-1c9e4a", 6, 12, 2, 96),
            ("srv-4f02d7", 3, 9, 1, 41),
            ("srv-8a6b31", 11, 14, 3, 212),
            ("srv-c27e90", 2, 11, 0, 3),
            ("srv-e5d418", 4, 13, 1, 58),
        ]
        .into_iter()
        .filter(|(id, ..)| !blocked.iter().any(|b| b == id))
        .map(|(id, devices, mins, circuits, gib)| Registered {
            id: id.into(),
            devices,
            until: m(mins),
            bytes: gib << 30,
            circuits,
            last_refusal: (id == "srv-c27e90").then(|| Refusal {
                reason: "connect".into(),
                at: now - Duration::from_secs(14 * 60),
            }),
        })
        .collect();
        let id = "12D3KooWRe1ayFakeDataForScreenshotsOnly7rX2mQ9vB4nT8kLp";
        Snapshot {
            version: crate::VERSION.into(),
            id: id.into(),
            ready: true,
            started: self.start,
            addrs: vec![
                format!("/dns4/relay.example.com/udp/443/quic-v1/p2p/{id}"),
                format!("/dns4/relay.example.com/tcp/443/tls/p2p/{id}"),
            ],
            port: 443,
            offer: self.offer.clone(),
            servers: 5,
            reservations: 5,
            circuits: 7,
            circuits_total: st.opened,
            bytes_total: st.bytes as i64,
            registrations: 9120,
            refused: self.refused.clone(),
            registered: reg,
            blocked,
            health: Health {
                state: "ok".into(),
                load: 40,
            },
            conns: ConnUse {
                open: 13,
                inbound: 13,
                budget: 352,
                unidentified_max: 88,
                memory_mib: 9.4,
                memory_max: 192,
                ..Default::default()
            },
            networks: NetworkUse {
                servers_max: 4,
                with_servers: 4,
                busiest_servers: 2,
                conns_max: 36,
                with_conns: 9,
                busiest_conns: 5,
                register_per_minute: 10,
                new_conn_burst: 36,
                new_conn_per_sec: 2,
                ..Default::default()
            },
            bps: 0,
        }
    }
}

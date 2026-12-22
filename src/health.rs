// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! How the relay is doing, as servers are told it, and the counts the admin
//! page shows. Coarse on purpose: anyone who can reach the relay may ask.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::config::Config;
use crate::protocol::Health;
use crate::util::since;

/// The load from which a relay says it is busy.
pub const BUSY_AT: i64 = 80;

/// How many new connections a second one address may make once its burst is spent.
pub const NEW_CONN_PER_SEC: i64 = 2;

/// How long Health is kept: relay-info is answered to anyone.
pub const HEALTH_FOR: Duration = Duration::from_secs(2);

/// Every connection the relay holds, against what its configuration allows.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ConnUse {
    pub open: i64,
    pub inbound: i64,
    pub outbound: i64,
    /// The most it holds at once.
    pub budget: i64,
    /// Connections that haven't said who they are yet, and the most it holds of them.
    pub unidentified: i64,
    pub unidentified_max: i64,
    /// What the process uses, of `memory_max` (WITTYRELAY_MEMORY_MIB).
    pub memory_mib: f64,
    pub memory_max: i64,
}

/// The limits for one network or one address, and how near the busiest one is.
#[derive(Clone, Debug, Default, Serialize)]
pub struct NetworkUse {
    pub servers_max: i64,
    pub with_servers: i64,
    pub busiest_servers: i64,
    pub servers_at_max: i64,
    pub conns_max: i64,
    pub with_conns: i64,
    pub busiest_conns: i64,
    pub conns_at_max: i64,
    pub register_per_minute: i64,
    pub new_conn_burst: i64,
    pub new_conn_per_sec: i64,
}

/// Says how many keys there are, the most any has, and how many are at limit.
pub fn busiest<K>(m: &HashMap<K, i64>, limit: i64) -> (i64, i64, i64) {
    let mut most = 0;
    let mut at = 0;
    for v in m.values() {
        most = most.max(*v);
        if limit > 0 && *v >= limit {
            at += 1;
        }
    }
    (m.len() as i64, most, at)
}

/// Bandwidth now, sampled from the bytes counter.
#[derive(Default)]
pub struct Meter {
    /// Bits a second, both ways, smoothed.
    pub bps: AtomicI64,
    last: Mutex<Option<(i64, SystemTime)>>,
}

impl Meter {
    pub fn sample(&self, total: i64, now: SystemTime) {
        let mut l = self.last.lock().unwrap();
        if let Some((last, at)) = *l {
            let dt = since(now, at);
            if dt > 0.0 {
                let bps = (total - last) as f64 * 8.0 / dt;
                let prev = self.bps.load(Relaxed) as f64;
                self.bps.store((prev / 2.0 + bps / 2.0) as i64, Relaxed);
            }
        }
        *l = Some((total, now));
    }

    /// Starts reading from here without counting the time since the last reading.
    pub fn rebase(&self, total: i64, now: SystemTime) {
        *self.last.lock().unwrap() = Some((total, now));
    }

    /// Nothing is open: no bandwidth now.
    pub fn rest(&self) {
        self.bps.store(0, Relaxed);
    }
}

/// Keeps Health for a moment.
#[derive(Default)]
pub struct HealthCache {
    pub inner: Mutex<Option<(Health, SystemTime)>>,
}

/// The inputs to the health calculation.
pub struct HealthInputs {
    pub servers: i64,
    pub circuits: i64,
    pub conns: i64,
    pub bps: i64,
    pub ready: bool,
}

pub fn health_of(cfg: &Config, i: &HealthInputs) -> Health {
    let l = &cfg.limits;
    let mut load = 0f64;
    let mut part = |n: f64, of: f64| {
        if of > 0.0 {
            load = load.max(n / of);
        }
    };
    part(i.servers as f64, l.servers as f64);
    part(i.circuits as f64, (l.servers * l.circuits) as f64);
    part(i.conns as f64, cfg.conn_budget() as f64);
    // Bytes are counted both ways together; the cap holds each way.
    part(i.bps as f64, 2.0 * l.total_kbps as f64 * 1000.0);
    let load = (((load * 10.0).round() as i64) * 10).min(100);
    let state = if !i.ready {
        "starting"
    } else if l.servers > 0 && i.servers >= l.servers {
        "full"
    } else if load >= BUSY_AT {
        "busy"
    } else {
        "ok"
    };
    Health {
        state: state.into(),
        load,
    }
}

/// The connections' address, for per-address counts, kept only as numbers.
pub type PerNet = HashMap<IpAddr, i64>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{conn_net_of, testutil::*};
    use std::time::UNIX_EPOCH;

    #[test]
    fn health_load() {
        let mut cfg = test_config();
        cfg.limits.servers = 10;
        cfg.limits.circuits = 4;
        cfg.limits.total_kbps = 1000;
        let mk = |servers, circuits, conns, bps| HealthInputs {
            servers,
            circuits,
            conns,
            bps,
            ready: true,
        };
        let h = health_of(&cfg, &mk(0, 0, 0, 0));
        assert!(h.state == "ok" && h.load == 0, "idle: {h:?}");
        // Device connections: 34 of 40 rounds to 90%.
        let h = health_of(&cfg, &mk(0, 34, 0, 0));
        assert!(
            h.state == "busy" && h.load == 90,
            "34 of 40 circuits: {h:?}"
        );
        // Bandwidth: 1000 kbit/s each way is 2 Mbit/s both ways; 1.3 Mbit/s is 70%.
        let h = health_of(&cfg, &mk(0, 0, 0, 1_300_000));
        assert!(h.state == "ok" && h.load == 70, "bandwidth: {h:?}");
        // All connections, against the budget.
        let h = health_of(&cfg, &mk(0, 0, cfg.conn_budget(), 0));
        assert!(h.state == "busy" && h.load == 100, "connections: {h:?}");
        // Servers full.
        let h = health_of(&cfg, &mk(10, 0, 0, 0));
        assert!(h.state == "full" && h.load == 100, "{h:?}");
        let h = health_of(
            &cfg,
            &HealthInputs {
                ready: false,
                ..mk(0, 0, 0, 0)
            },
        );
        assert_eq!(h.state, "starting");
    }

    #[test]
    fn meter() {
        let m = Meter::default();
        let t0 = UNIX_EPOCH + Duration::from_secs(1000);
        m.sample(0, t0);
        m.sample(1_000_000, t0 + Duration::from_secs(1)); // 8 Mbit/s, halved by smoothing
        assert_eq!(m.bps.load(Relaxed), 4_000_000);
        m.sample(2_000_000, t0 + Duration::from_secs(2));
        assert_eq!(m.bps.load(Relaxed), 6_000_000);
    }

    #[test]
    fn ipv6_connections_count_by_56() {
        let a = conn_net_of(ip("2001:db8:0:ff::1"));
        let b = conn_net_of(ip("2001:db8:0:1::2"));
        assert_eq!(a, b, "one /56 counted as two");
        assert_ne!(
            conn_net_of(ip("2001:db8:0:100::1")),
            b,
            "two /56s counted as one"
        );
    }
}

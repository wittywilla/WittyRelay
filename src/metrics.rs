// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Counters kept with atomics and written in Prometheus' text format by hand:
//! a scrape costs nothing, and the relay needs no metrics library.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use libp2p::PeerId;

use crate::circuit::pace::Bucket;

/// What one registered server has used: bytes carried, circuits now, and why
/// the relay last said no to someone reaching it.
#[derive(Default)]
pub struct ServerUse {
    pub bytes: AtomicI64,
    pub circuits: AtomicI64,
    /// Set while the server is blocked: its open circuits end at their next write.
    pub blocked: AtomicBool,
    /// What it is held to once its month is used up, all its connections together.
    slow: RwLock<Option<Arc<Bucket>>>,
    last_refusal: Mutex<Option<(String, SystemTime)>>,
}

impl ServerUse {
    /// Holds what it carries from now on to `to`, or lets it go at full speed again.
    pub fn slow(&self, to: Option<Arc<Bucket>>) {
        if to.is_some() || self.is_slow() {
            *self.slow.write().unwrap() = to;
        }
    }

    pub fn is_slow(&self) -> bool {
        self.slow.read().unwrap().is_some()
    }

    /// How long to wait before `n` more bytes.
    pub fn wait_for(&self, n: usize) -> std::time::Duration {
        let slow = self.slow.read().unwrap();
        slow.as_ref()
            .map_or(std::time::Duration::ZERO, |b| b.take(n))
    }

    pub fn refused(&self, reason: &str, at: SystemTime) {
        *self.last_refusal.lock().unwrap() = Some((reason.to_string(), at));
    }

    pub fn last_refusal(&self) -> Option<(String, SystemTime)> {
        self.last_refusal.lock().unwrap().clone()
    }
}

/// Use per server, made when the first circuit to it opens or someone is
/// refused. Kept only for registered servers and ones with a circuit open.
#[derive(Default)]
pub struct Usage {
    map: Mutex<HashMap<PeerId, Arc<ServerUse>>>,
}

impl Usage {
    pub fn of(&self, p: &PeerId) -> Arc<ServerUse> {
        self.map.lock().unwrap().entry(*p).or_default().clone()
    }

    /// Every server's use.
    pub fn all(&self) -> Vec<(PeerId, Arc<ServerUse>)> {
        let map = self.map.lock().unwrap();
        map.iter().map(|(p, u)| (*p, u.clone())).collect()
    }

    /// The server's use if any has been counted.
    pub fn get(&self, p: &PeerId) -> Option<Arc<ServerUse>> {
        self.map.lock().unwrap().get(p).cloned()
    }

    /// Forgets servers `keep` doesn't name that carry nothing now.
    pub fn prune(&self, keep: impl Fn(&PeerId) -> bool) {
        self.map
            .lock()
            .unwrap()
            .retain(|p, u| keep(p) || u.circuits.load(Relaxed) > 0);
    }
}

pub struct Metrics {
    pub start: SystemTime,
    /// Registered now.
    pub servers: AtomicI64,
    /// Places held now.
    pub reservations: AtomicI64,
    /// Relayed connections open now.
    pub circuits: AtomicI64,
    pub circuits_all: AtomicI64,
    pub bytes: AtomicI64,
    /// Registrations accepted, renewals included.
    pub registered: AtomicI64,
    /// Times a timer woke the relay's own housekeeping (idle: none).
    pub wakeups: AtomicI64,
    pub usage: Usage,
    refusal: Mutex<BTreeMap<String, i64>>,
    wake: tokio::sync::watch::Sender<u64>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Metrics {
            start: SystemTime::now(),
            servers: 0.into(),
            reservations: 0.into(),
            circuits: 0.into(),
            circuits_all: 0.into(),
            bytes: 0.into(),
            registered: 0.into(),
            wakeups: 0.into(),
            usage: Usage::default(),
            refusal: Mutex::new(BTreeMap::new()),
            wake: tokio::sync::watch::channel(0).0,
        }
    }

    /// Something happened that housekeeping's timers depend on (a circuit
    /// opened, a server registered): whoever sleeps until a deadline looks again.
    pub fn wake(&self) {
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake.subscribe()
    }

    pub fn refused(&self, reason: &str) {
        *self
            .refusal
            .lock()
            .unwrap()
            .entry(reason.to_string())
            .or_insert(0) += 1;
    }

    pub fn refusals(&self) -> BTreeMap<String, i64> {
        self.refusal.lock().unwrap().clone()
    }

    pub fn write(&self, w: &mut String) {
        let mut g = |name: &str, help: &str, kind: &str, v: i64| {
            let _ = write!(
                w,
                "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {v}\n"
            );
        };
        let up = SystemTime::now()
            .duration_since(self.start)
            .unwrap_or_default()
            .as_secs() as i64;
        g(
            "wittyrelay_up_seconds",
            "Seconds since the relay started.",
            "gauge",
            up,
        );
        g(
            "wittyrelay_servers",
            "Servers registered now.",
            "gauge",
            self.servers.load(Relaxed),
        );
        g(
            "wittyrelay_reservations",
            "Places held on the relay now.",
            "gauge",
            self.reservations.load(Relaxed),
        );
        g(
            "wittyrelay_circuits",
            "Relayed connections open now.",
            "gauge",
            self.circuits.load(Relaxed),
        );
        g(
            "wittyrelay_circuits_total",
            "Relayed connections opened.",
            "counter",
            self.circuits_all.load(Relaxed),
        );
        g(
            "wittyrelay_relayed_bytes_total",
            "Bytes passed on, both ways.",
            "counter",
            self.bytes.load(Relaxed),
        );
        g(
            "wittyrelay_registrations_total",
            "Registrations accepted, renewals included.",
            "counter",
            self.registered.load(Relaxed),
        );
        g(
            "wittyrelay_timer_wakeups_total",
            "Times a housekeeping timer woke the relay: none while nothing is held.",
            "counter",
            self.wakeups.load(Relaxed),
        );
        let _ = write!(
            w,
            "# HELP wittyrelay_refused_total Requests refused, by reason.\n# TYPE wittyrelay_refused_total counter\n"
        );
        for (k, v) in self.refusal.lock().unwrap().iter() {
            let _ = writeln!(w, "wittyrelay_refused_total{{reason={k:?}}} {v}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_are_written_in_prometheus_text() {
        let m = Metrics::new();
        m.refused("key");
        m.refused("key");
        let mut s = String::new();
        m.write(&mut s);
        assert!(s.contains("wittyrelay_servers 0"));
        assert!(s.contains("wittyrelay_refused_total{reason=\"key\"} 2"));
    }
}

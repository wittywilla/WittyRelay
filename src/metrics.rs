// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Counters kept with atomics and written in Prometheus' text format by hand:
//! a scrape costs nothing, and the relay needs no metrics library.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::SystemTime;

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
    refusal: Mutex<BTreeMap<String, i64>>,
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
            refusal: Mutex::new(BTreeMap::new()),
        }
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

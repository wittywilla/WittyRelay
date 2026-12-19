// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::util::since;

pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);

struct Sample {
    at: SystemTime,
    bytes: i64,
    circuits: i64,
}

/// The last few minutes of the relay's counters, sampled every few seconds:
/// enough for the rate now, the peak, connections a minute, and a small graph.
/// The peak is kept since the start.
pub struct History {
    max: usize,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    list: VecDeque<Sample>,
    peak: f64,
    peak_at: Option<SystemTime>,
}

pub struct Rates {
    /// Bits a second, over the last sample.
    pub now: f64,
    pub peak: f64,
    pub peak_at: Option<SystemTime>,
    /// Device connections opened in the last minute.
    pub per_minute: i64,
    pub rates: Vec<f64>,
}

impl History {
    pub fn new(n: usize) -> Self {
        History {
            max: n,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn add(&self, at: SystemTime, bytes: i64, circuits: i64) {
        let mut h = self.inner.lock().unwrap();
        if let Some(prev) = h.list.back() {
            let dt = since(at, prev.at);
            if dt > 0.0 {
                let bps = (bytes - prev.bytes) as f64 * 8.0 / dt;
                if bps > h.peak {
                    h.peak = bps;
                    h.peak_at = Some(at);
                }
            }
        }
        if h.list.len() >= self.max {
            h.list.pop_front();
        }
        h.list.push_back(Sample {
            at,
            bytes,
            circuits,
        });
    }

    /// When the last reading was taken.
    pub fn last_at(&self) -> Option<SystemTime> {
        self.inner.lock().unwrap().list.back().map(|s| s.at)
    }

    pub fn rates(&self) -> Rates {
        let h = self.inner.lock().unwrap();
        let mut out = Rates {
            now: 0.0,
            peak: h.peak,
            peak_at: h.peak_at,
            per_minute: 0,
            rates: vec![],
        };
        let n = h.list.len();
        for i in 1..n {
            let (a, b) = (&h.list[i - 1], &h.list[i]);
            let dt = since(b.at, a.at);
            out.rates.push(if dt > 0.0 {
                (b.bytes - a.bytes) as f64 * 8.0 / dt
            } else {
                0.0
            });
        }
        if let Some(l) = out.rates.last() {
            out.now = *l;
        }
        if n > 0 {
            let last = &h.list[n - 1];
            let mut base = &h.list[0];
            for i in (0..n).rev() {
                if since(last.at, h.list[i].at) >= 60.0 {
                    base = &h.list[i];
                    break;
                }
            }
            out.per_minute = last.circuits - base.circuits;
        }
        out
    }
}

/// The rates as an SVG polyline's points in a w by h box, the newest at the
/// right. Server-drawn, so the page needs no chart script.
pub fn sparkline(rs: &[f64], w: f64, h: f64, slots: usize) -> String {
    if rs.is_empty() {
        return String::new();
    }
    let mut top = rs.iter().cloned().fold(0.0, f64::max);
    if top <= 0.0 {
        top = 1.0;
    }
    let step = w / (slots.max(2) - 1) as f64;
    let start = w - step * (rs.len() - 1) as f64;
    let mut b = String::new();
    for (i, r) in rs.iter().enumerate() {
        let x = start + step * i as f64;
        let y = h - 2.0 - (r / top) * (h - 4.0);
        b.push_str(&format!("{x:.1},{y:.1} "));
    }
    b.trim().to_string()
}

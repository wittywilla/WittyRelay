// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The JSON log on standard output, and the last warnings and errors kept for
//! the admin page. Only the message and two attributes (reason and err) are
//! kept there, never addresses, names or anything else a log line carries.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::util::fmt_rfc3339;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl Level {
    pub fn of(s: &str) -> Level {
        match s.to_lowercase().as_str() {
            "debug" => Level::Debug,
            "warn" => Level::Warn,
            "error" => Level::Error,
            _ => Level::Info,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
    fn from_u8(n: u8) -> Level {
        match n {
            0 => Level::Debug,
            2 => Level::Warn,
            3 => Level::Error,
            _ => Level::Info,
        }
    }
}

/// A warning or error kept for the admin page.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LogEntry {
    pub time: SystemTime,
    pub level: String,
    pub message: String,
    pub reason: String,
    pub err: String,
}

/// Keeps the last warnings and errors.
pub struct LogRing {
    max: usize,
    list: Mutex<VecDeque<LogEntry>>,
}

impl LogRing {
    pub fn new(n: usize) -> Self {
        LogRing {
            max: n,
            list: Mutex::new(VecDeque::new()),
        }
    }
    pub fn add(&self, e: LogEntry) {
        let mut l = self.list.lock().unwrap();
        if l.len() >= self.max {
            l.pop_front();
        }
        l.push_back(e);
    }
    /// Newest first.
    pub fn recent(&self) -> Vec<LogEntry> {
        self.list.lock().unwrap().iter().rev().cloned().collect()
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.len() > n {
        let mut end = n;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    } else {
        s.to_string()
    }
}

enum Sink {
    Stdout,
    Discard,
}

/// The logger: JSON lines to a sink, warnings and errors to the ring.
#[derive(Clone)]
pub struct Logger {
    level: Arc<AtomicU8>,
    ring: Arc<LogRing>,
    sink: Arc<Sink>,
    now: Arc<dyn Fn() -> SystemTime + Send + Sync>,
}

impl Logger {
    pub fn stdout(level: Level, ring: Arc<LogRing>) -> Self {
        Logger {
            level: Arc::new(AtomicU8::new(level as u8)),
            ring,
            sink: Arc::new(Sink::Stdout),
            now: Arc::new(SystemTime::now),
        }
    }
    /// Keeps warnings and errors in the ring and writes nothing.
    pub fn discard(ring: Arc<LogRing>) -> Self {
        Logger {
            level: Arc::new(AtomicU8::new(Level::Info as u8)),
            ring,
            sink: Arc::new(Sink::Discard),
            now: Arc::new(SystemTime::now),
        }
    }
    pub fn with_clock(mut self, now: Arc<dyn Fn() -> SystemTime + Send + Sync>) -> Self {
        self.now = now;
        self
    }
    pub fn ring(&self) -> &Arc<LogRing> {
        &self.ring
    }
    pub fn level(&self) -> Level {
        Level::from_u8(self.level.load(Relaxed))
    }
    pub fn set_level(&self, l: Level) {
        self.level.store(l as u8, Relaxed);
    }

    pub fn log(&self, level: Level, msg: &str, attrs: &[(&str, &str)]) {
        let now = (self.now)();
        if level >= Level::Warn {
            let mut e = LogEntry {
                time: now,
                level: level.name().to_string(),
                message: clip(msg, 300),
                reason: String::new(),
                err: String::new(),
            };
            for (k, v) in attrs {
                match *k {
                    "reason" => e.reason = clip(v, 60),
                    "err" => e.err = clip(v, 300),
                    _ => {}
                }
            }
            self.ring.add(e);
        }
        if level < self.level() {
            return;
        }
        if let Sink::Stdout = *self.sink {
            let mut m = serde_json::Map::new();
            m.insert("time".into(), fmt_rfc3339(now).into());
            m.insert("level".into(), level.name().into());
            m.insert("msg".into(), msg.into());
            for (k, v) in attrs {
                m.insert((*k).into(), (*v).into());
            }
            let mut line = serde_json::to_vec(&m).unwrap_or_default();
            line.push(b'\n');
            let _ = std::io::stdout().lock().write_all(&line);
        }
    }
    pub fn debug(&self, msg: &str, attrs: &[(&str, &str)]) {
        self.log(Level::Debug, msg, attrs)
    }
    pub fn info(&self, msg: &str, attrs: &[(&str, &str)]) {
        self.log(Level::Info, msg, attrs)
    }
    pub fn warn(&self, msg: &str, attrs: &[(&str, &str)]) {
        self.log(Level::Warn, msg, attrs)
    }
    pub fn error(&self, msg: &str, attrs: &[(&str, &str)]) {
        self.log(Level::Error, msg, attrs)
    }
    /// A line straight to the log, past the level and the ring: for the setup token.
    pub fn always(&self, msg: &str, attrs: &[(&str, &str)]) {
        let prev = self.level();
        let _ = prev;
        if let Sink::Stdout = *self.sink {
            let mut m = serde_json::Map::new();
            m.insert("time".into(), fmt_rfc3339((self.now)()).into());
            m.insert("level".into(), "INFO".into());
            m.insert("msg".into(), msg.into());
            for (k, v) in attrs {
                m.insert((*k).into(), (*v).into());
            }
            let mut line = serde_json::to_vec(&m).unwrap_or_default();
            line.push(b'\n');
            let _ = std::io::stdout().lock().write_all(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_ring_keeps_only_message_reason_and_error() {
        let ring = Arc::new(LogRing::new(3));
        let log = Logger::discard(ring.clone());
        log.info("not kept: info", &[]);
        log.warn(
            "registration refused",
            &[
                ("from", "203.0.113.9"),
                ("reason", "key"),
                ("key", "the-secret-key"),
                ("server", "12D3KooW"),
            ],
        );
        log.error("broke", &[("err", "disk full")]);
        for _ in 0..3 {
            log.warn("filler", &[("n", "0")]);
        }
        let got = ring.recent();
        assert!(
            got.len() == 3 && got[0].message == "filler",
            "ring: {got:?}"
        );

        let ring = Arc::new(LogRing::new(10));
        let log = Logger::discard(ring.clone());
        log.warn(
            "registration refused",
            &[
                ("from", "203.0.113.9"),
                ("reason", "key"),
                ("key", "the-secret-key"),
                ("server", "12D3KooW"),
            ],
        );
        log.error("broke", &[("err", "disk full")]);
        let got = ring.recent();
        assert!(
            got.len() == 2 && got[0].err == "disk full" && got[1].reason == "key",
            "ring: {got:?}"
        );
        let b = format!("{got:?}");
        for s in ["203.0.113.9", "the-secret-key", "12D3KooW"] {
            assert!(!b.contains(s), "the ring kept {s}: {b}");
        }
    }
}

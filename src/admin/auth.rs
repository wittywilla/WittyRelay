// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The admin password is kept as an argon2id hash in admin.json in the data
//! directory, next to the relay's key. It is read on every sign-in, so
//! `wittyrelay admin-password` takes effect without a restart.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD as B64;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::util::{Clock, dur_between, fill_random, fmt_rfc3339, random_token};

// argon2id at OWASP's recommended minimum (19 MiB, 2 passes): about 30 ms, and
// one at a time (HASH_LOCK), so sign-ins can't run the relay out of memory.
pub const ARGON_TIME: u32 = 2;
pub const ARGON_MEMORY: u32 = 19 * 1024;
pub const ARGON_THREADS: u32 = 1;
pub const ARGON_KEY_LEN: usize = 32;
pub const MIN_PASSWORD: usize = 10;
pub const MAX_PASSWORD: usize = 256;

static HASH_LOCK: Mutex<()> = Mutex::new(());

fn argon_into(pw: &[u8], salt: &[u8], t: u32, m: u32, p: u32, out: &mut [u8]) -> bool {
    let Ok(params) = Params::new(m, t, p, Some(out.len())) else {
        return false;
    };
    let _g = HASH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(pw, salt, out)
        .is_ok()
}

/// An argon2id hash in the PHC string format.
pub fn hash_password(pw: &str) -> String {
    let mut salt = [0u8; 16];
    fill_random(&mut salt);
    let mut key = [0u8; ARGON_KEY_LEN];
    argon_into(
        pw.as_bytes(),
        &salt,
        ARGON_TIME,
        ARGON_MEMORY,
        ARGON_THREADS,
        &mut key,
    );
    format!(
        "$argon2id$v=19$m={ARGON_MEMORY},t={ARGON_TIME},p={ARGON_THREADS}${}${}",
        B64.encode(salt),
        B64.encode(key)
    )
}

/// Says whether `pw` is the one `hash` was made from.
pub fn check_password(hash: &str, pw: &str) -> bool {
    let parts: Vec<&str> = hash.split('$').collect();
    if parts.len() != 6 || parts[1] != "argon2id" {
        return false;
    }
    if parts[2] != "v=19" {
        return false;
    }
    let Some(rest) = parts[3].strip_prefix("m=") else {
        return false;
    };
    let mut it = rest.split(',');
    let (Some(m), Some(t), Some(p), None) = (it.next(), it.next(), it.next(), it.next()) else {
        return false;
    };
    let (Some(t), Some(p)) = (t.strip_prefix("t="), p.strip_prefix("p=")) else {
        return false;
    };
    let (Ok(m), Ok(t), Ok(p)) = (m.parse::<u32>(), t.parse::<u32>(), p.parse::<u32>()) else {
        return false;
    };
    if !(8 * 1024..=256 * 1024).contains(&m) || !(1..=10).contains(&t) || !(1..=4).contains(&p) {
        return false;
    }
    let (Ok(salt), Ok(want)) = (B64.decode(parts[4]), B64.decode(parts[5])) else {
        return false;
    };
    if want.len() < 16 || want.len() > 64 || salt.len() < 8 {
        return false;
    }
    let mut got = vec![0u8; want.len()];
    if !argon_into(pw.as_bytes(), &salt, t, m, p, &mut got) {
        return false;
    }
    got.ct_eq(&want).unwrap_u8() == 1
}

/// Hashing on a thread that may block, so the runtime keeps serving.
pub async fn hash_password_async(pw: String) -> String {
    tokio::task::spawn_blocking(move || hash_password(&pw))
        .await
        .unwrap_or_default()
}

pub async fn check_password_async(hash: String, pw: String) -> bool {
    tokio::task::spawn_blocking(move || check_password(&hash, &pw))
        .await
        .unwrap_or(false)
}

/// Says what is wrong with a password being set, if anything.
pub fn check_new_password(pw: &str, again: &str) -> String {
    if pw != again {
        "The two passwords aren't the same.".into()
    } else if pw.chars().count() < MIN_PASSWORD {
        format!("Use at least {MIN_PASSWORD} characters.")
    } else if pw.len() > MAX_PASSWORD {
        format!("Use at most {MAX_PASSWORD} characters.")
    } else {
        String::new()
    }
}

/// Where the hash is kept.
pub fn password_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("admin.json")
}

pub fn read_hash(data_dir: &str) -> Result<String, String> {
    let b = std::fs::read(password_path(data_dir)).map_err(|e| e.to_string())?;
    let v: serde_json::Value =
        serde_json::from_slice(&b).map_err(|_| "admin.json isn't readable".to_string())?;
    match v.get("hash").and_then(|h| h.as_str()) {
        Some(h) if !h.is_empty() => Ok(h.to_string()),
        _ => Err("admin.json isn't readable".into()),
    }
}

/// Keeps an already made hash in the data directory.
pub fn write_hash(data_dir: &str, hash: &str) -> Result<(), String> {
    let v = serde_json::json!({"hash": hash, "set": fmt_rfc3339(SystemTime::now())});
    let mut out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    out.push('\n');
    crate::settings::write_atomic(&password_path(data_dir), out.as_bytes())
        .map_err(|e| e.to_string())
}

/// Hashes `pw` and keeps the hash in the data directory.
pub fn set_password(data_dir: &str, pw: &str) -> Result<(), String> {
    write_hash(data_dir, &hash_password(pw))
}

pub fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

/// One signed-in browser. The cookie holds a random token; only its hash is
/// kept here, so a memory dump can't be replayed as a cookie.
#[derive(Clone)]
pub struct Session {
    pub csrf: String,
    pub created: SystemTime,
    pub seen: SystemTime,
}

pub const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);
pub const SESSION_MAX: Duration = Duration::from_secs(12 * 3600);
pub const MAX_SESSIONS: usize = 32;

pub struct Sessions {
    pub m: Mutex<HashMap<[u8; 32], Session>>,
    now: Clock,
}

impl Sessions {
    pub fn new(now: Clock) -> Self {
        Sessions {
            m: Mutex::new(HashMap::new()),
            now,
        }
    }

    fn expired(s: &Session, now: SystemTime) -> bool {
        dur_between(now, s.seen) > SESSION_IDLE || dur_between(now, s.created) > SESSION_MAX
    }

    /// Makes a session, dropping the oldest when there are too many.
    pub fn start(&self) -> (String, Session) {
        let mut m = self.m.lock().unwrap();
        let now = (self.now)();
        m.retain(|_, v| !Self::expired(v, now));
        if m.len() >= MAX_SESSIONS
            && let Some(oldest) = m.iter().min_by_key(|(_, v)| v.created).map(|(k, _)| *k)
        {
            m.remove(&oldest);
        }
        let token = random_token(32);
        let sess = Session {
            csrf: random_token(32),
            created: now,
            seen: now,
        };
        m.insert(digest(&token), sess.clone());
        (token, sess)
    }

    /// The live session for `token`, if any, and marks it seen.
    pub fn get(&self, token: &str) -> Option<Session> {
        if token.is_empty() || token.len() > 100 {
            return None;
        }
        let mut m = self.m.lock().unwrap();
        let k = digest(token);
        let now = (self.now)();
        let s = m.get_mut(&k)?;
        if Self::expired(s, now) {
            m.remove(&k);
            return None;
        }
        s.seen = now;
        Some(s.clone())
    }

    pub fn end(&self, token: &str) {
        self.m.lock().unwrap().remove(&digest(token));
    }

    /// Signs out every other browser, after a password change.
    pub fn end_all_but(&self, token: &str) {
        let keep = digest(token);
        self.m.lock().unwrap().retain(|k, _| *k == keep);
    }
}

/// Counts failed sign-ins per address and in all, in a sliding window. Too many
/// and sign-in is refused, right password or not, until the window passes. The
/// table is bounded: a flood of addresses fills the overall count instead.
pub struct Limiter {
    per_key: usize,
    overall: usize,
    span: Duration,
    inner: Mutex<LimInner>,
    now: Clock,
}

#[derive(Default)]
struct LimInner {
    tries: HashMap<String, Vec<SystemTime>>,
    all: Vec<SystemTime>,
}

impl Limiter {
    pub fn new(per_key: usize, overall: usize, span: Duration, now: Clock) -> Self {
        Limiter {
            per_key,
            overall,
            span,
            inner: Mutex::new(LimInner::default()),
            now,
        }
    }

    fn prune(&self, list: &mut Vec<SystemTime>, now: SystemTime) {
        list.retain(|t| dur_between(now, *t) < self.span);
    }

    /// Whether `key` may not try now, and for how long.
    pub fn blocked(&self, key: &str) -> Option<Duration> {
        let mut g = self.inner.lock().unwrap();
        let now = (self.now)();
        let mut all = std::mem::take(&mut g.all);
        self.prune(&mut all, now);
        g.all = all;
        let mut list = g.tries.remove(key).unwrap_or_default();
        self.prune(&mut list, now);
        let res = if list.len() >= self.per_key {
            Some(self.span.saturating_sub(dur_between(now, list[0])))
        } else if g.all.len() >= self.overall {
            Some(self.span.saturating_sub(dur_between(now, g.all[0])))
        } else {
            None
        };
        if !list.is_empty() {
            g.tries.insert(key.to_string(), list);
        }
        res
    }

    pub fn failed(&self, key: &str) {
        let mut g = self.inner.lock().unwrap();
        let now = (self.now)();
        if g.tries.len() > 4096 {
            let span = self.span;
            g.tries
                .retain(|_, l| l.iter().any(|t| dur_between(now, *t) < span));
        }
        if g.tries.contains_key(key) || g.tries.len() <= 4096 {
            g.tries.entry(key.to_string()).or_default().push(now);
        }
        g.all.push(now);
    }

    pub fn succeeded(&self, key: &str) {
        self.inner.lock().unwrap().tries.remove(key);
    }
}

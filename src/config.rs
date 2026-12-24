// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Everything the relay is set up with: a JSON file (WITTYRELAY_CONFIG, or
//! /config/wittyrelay.json if it exists, or wittyrelay.json in the data
//! directory), then environment variables, which win.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use libp2p::Multiaddr;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::util::{format_go_duration, parse_go_duration};

/// A duration that reads "15m" as well as a number of seconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dur(pub Duration);

impl Serialize for Dur {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_go_duration(self.0))
    }
}

impl<'de> Deserialize<'de> for Dur {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl de::Visitor<'_> for V {
            type Value = Dur;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a duration is \"15m\" or a number of seconds")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Dur, E> {
                parse_go_duration(v).map(Dur).map_err(E::custom)
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Dur, E> {
                if v < 0.0 || !v.is_finite() || v > 9e9 {
                    return Err(E::custom("a duration is \"15m\" or a number of seconds"));
                }
                Ok(Dur(Duration::from_secs_f64(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Dur, E> {
                self.visit_f64(v as f64)
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Dur, E> {
                self.visit_f64(v as f64)
            }
        }
        d.deserialize_any(V)
    }
}

/// Where the admin page is served. Off unless `listen` is set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Admin {
    /// A host:port, such as "127.0.0.1:8081" ("" for off).
    pub listen: String,
    /// Names the page may be reached by besides localhost and IP addresses.
    pub hosts: Vec<String>,
}

/// What the relay allows. Every one is told to servers before use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default, rename_all = "camelCase")]
pub struct Limits {
    pub kbps: i64,
    pub total_kbps: i64,
    pub max_height: i64,
    #[serde(rename = "dataMiB")]
    pub data_mib: i64,
    pub minutes: i64,
    pub servers: i64,
    pub circuits: i64,
    #[serde(rename = "perIP")]
    pub per_ip: i64,
    pub register_per_minute: i64,
    pub devices_per_server: i64,
    #[serde(rename = "memoryMiB")]
    pub memory_mib: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            kbps: 8000,
            total_kbps: 50000,
            max_height: 1080,
            data_mib: 4096,
            minutes: 180,
            servers: 32,
            circuits: 8,
            per_ip: 4,
            register_per_minute: 10,
            devices_per_server: 512,
            memory_mib: 192,
        }
    }
}

/// A callback shown every piece passed on (tests only).
#[derive(Clone, Default)]
pub struct Tap(pub Option<Arc<dyn Fn(&[u8]) + Send + Sync>>);

impl fmt::Debug for Tap {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Tap")
    }
}

impl PartialEq for Tap {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default, rename_all = "camelCase")]
pub struct Config {
    pub name: String,
    pub note: String,
    pub port: i64,
    pub listen: Vec<String>,
    pub announce: Vec<String>,
    pub http: String,
    pub data_dir: String,
    pub access: String,
    pub keys: Vec<String>,
    pub allow_private: bool,
    pub limits: Limits,
    #[serde(rename = "registerTTL")]
    pub register_ttl: Dur,
    pub metrics_token: String,
    pub log_level: String,
    pub admin: Admin,
    /// The access key this start made, to be shown once.
    #[serde(skip)]
    pub new_key: Option<String>,
    /// For tests: how long a registration may take.
    #[serde(skip)]
    pub register_wait: Option<Duration>,
    /// For tests: shown every piece passed on.
    #[serde(skip)]
    pub tap: Tap,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "WittyRelay".into(),
            note: String::new(),
            port: 4001,
            listen: vec![],
            announce: vec![],
            http: ":8080".into(),
            data_dir: default_data_dir(),
            access: "key".into(),
            keys: vec![],
            allow_private: false,
            limits: Limits::default(),
            register_ttl: Dur(Duration::from_secs(15 * 60)),
            metrics_token: String::new(),
            log_level: "info".into(),
            admin: Admin::default(),
            new_key: None,
            register_wait: None,
            tap: Tap::default(),
        }
    }
}

/// Reads a JSON configuration file's text over the defaults, refusing unknown fields.
pub fn parse_file(text: &str) -> Result<Config, String> {
    serde_json::from_str::<Config>(text).map_err(|e| e.to_string())
}

fn getenv(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `WITTYRELAY_CONFIG`, or /config/wittyrelay.json if it exists, or
/// wittyrelay.json in the data directory. The bool says whether it is there yet.
pub fn config_path() -> (PathBuf, bool) {
    config_path_with(&getenv)
}

pub fn config_path_with(get: &dyn Fn(&str) -> Option<String>) -> (PathBuf, bool) {
    if let Some(p) = lookup(get, "WITTYRELAY_CONFIG") {
        let p = PathBuf::from(p);
        let e = p.exists();
        return (p, e);
    }
    let fixed = Path::new("/config/wittyrelay.json");
    if fixed.exists() {
        return (fixed.to_path_buf(), true);
    }
    let dir = lookup(get, "WITTYRELAY_DATA_DIR").unwrap_or_else(|| Config::default().data_dir);
    let p = Path::new(&dir).join("wittyrelay.json");
    let e = p.exists();
    (p, e)
}

/// `/data` where it is there (the container's volume), else a folder of this user's own.
fn default_data_dir() -> String {
    if Path::new("/data").is_dir() {
        return "/data".into();
    }
    let own = getenv("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| getenv("LOCALAPPDATA"))
        .map(PathBuf::from)
        .or_else(|| getenv("HOME").map(|h| Path::new(&h).join(".local/share")));
    own.map_or_else(
        || "wittyrelay-data".into(),
        |d| d.join("wittyrelay").display().to_string(),
    )
}

/// Reads the file (if any) and the environment. A relay that needs keys and was
/// given none uses one of its own, made the first time and kept in the data folder.
pub fn load() -> Result<Config, (Config, String)> {
    with_own_key(load_with(&getenv, &|p| std::fs::read(p)))
}

/// Gives a configuration whose only fault is having no key the relay's own.
fn with_own_key(loaded: Result<Config, (Config, String)>) -> Result<Config, (Config, String)> {
    let Err((mut c, why)) = loaded else {
        return loaded;
    };
    let only_the_key = c.access == "key" && c.keys.is_empty() && c.check() == Err(why.clone());
    if !only_the_key || getenv("WITTYRELAY_KEYS_FILE").is_some() {
        return Err((c, why));
    }
    match own_key(&c.data_dir) {
        Ok((key, new)) => {
            c.new_key = new.then(|| key.clone());
            c.keys = vec![key];
            match c.check() {
                Ok(()) => Ok(c),
                Err(e) => Err((c, e)),
            }
        }
        Err(e) => Err((c, e)),
    }
}

/// Adds the relay's own key, if it made one, to a key relay that names none.
pub fn fill_own_key(c: &mut Config) {
    if c.access == "key"
        && c.keys.is_empty()
        && let Ok(key) = std::fs::read_to_string(Path::new(&c.data_dir).join("access.key"))
    {
        c.keys = vec![key.trim().to_string()];
    }
}

/// The key in `access.key`, and whether it was made now.
fn own_key(dir: &str) -> Result<(String, bool), String> {
    let path = Path::new(dir).join("access.key");
    let kept = |e: std::io::Error| format!("keeping an access key in {dir}: {e}");
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok((text.trim().to_string(), false)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut b = [0u8; 24];
            crate::util::fill_random(&mut b);
            let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
            crate::settings::make_private_dir(Path::new(dir)).map_err(kept)?;
            crate::settings::write_atomic(&path, format!("{key}\n").as_bytes())
                .map_err(|e| format!("keeping an access key in {dir}: {e}"))?;
            Ok((key, true))
        }
        Err(e) => Err(kept(e)),
    }
}

pub type ReadFile<'a> = &'a dyn Fn(&str) -> std::io::Result<Vec<u8>>;

pub fn load_with(
    get: &dyn Fn(&str) -> Option<String>,
    read: ReadFile,
) -> Result<Config, (Config, String)> {
    let mut c = Config::default();
    let (path, exists) = config_path_with(get);
    let explicit = lookup(get, "WITTYRELAY_CONFIG").is_some();
    if explicit || exists {
        let shown = path.display().to_string();
        let b = std::fs::read(&path).map_err(|e| (c.clone(), format!("reading {shown}: {e}")))?;
        c = parse_file(&String::from_utf8_lossy(&b))
            .map_err(|e| (Config::default(), format!("reading {shown}: {e}")))?;
    }
    c.from_env(get, read).map_err(|e| (c.clone(), e))?;
    c.check().map_err(|e| (c.clone(), e))?;
    Ok(c)
}

/// The variable's value, trimmed, if it is set to something.
pub fn lookup(get: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    let v = get(name)?;
    let v = v.trim().to_string();
    if v.is_empty() { None } else { Some(v) }
}

fn split_list(v: &str) -> Vec<String> {
    v.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

impl Config {
    /// Applies the environment over the configuration.
    pub fn from_env(
        &mut self,
        get: &dyn Fn(&str) -> Option<String>,
        read: ReadFile,
    ) -> Result<(), String> {
        let bad: Vec<String> = vec![];
        let mut unreadable: Vec<String> = vec![];
        let s = |name: &str, to: &mut String| {
            if let Some(v) = lookup(get, name) {
                *to = v;
            }
        };
        let l = |name: &str, to: &mut Vec<String>| {
            if let Some(v) = lookup(get, name) {
                *to = split_list(&v);
            }
        };
        let bad = std::cell::RefCell::new(bad);
        let n = |name: &str, to: &mut i64| {
            if let Some(v) = lookup(get, name) {
                match v.parse::<i64>() {
                    Ok(x) => *to = x,
                    Err(_) => bad.borrow_mut().push(name.to_string()),
                }
            }
        };
        s("WITTYRELAY_NAME", &mut self.name);
        s("WITTYRELAY_NOTE", &mut self.note);
        n("WITTYRELAY_PORT", &mut self.port);
        l("WITTYRELAY_LISTEN", &mut self.listen);
        l("WITTYRELAY_ANNOUNCE", &mut self.announce);
        s("WITTYRELAY_HTTP", &mut self.http);
        s("WITTYRELAY_DATA_DIR", &mut self.data_dir);
        s("WITTYRELAY_ACCESS", &mut self.access);
        l("WITTYRELAY_KEYS", &mut self.keys);
        s("WITTYRELAY_METRICS_TOKEN", &mut self.metrics_token);
        // Secrets can come from files instead (Docker secrets, a mounted file).
        if let Some(p) = lookup(get, "WITTYRELAY_KEYS_FILE") {
            match read(&p) {
                Ok(b) => {
                    let v = String::from_utf8_lossy(&b).trim().to_string();
                    self.keys = v
                        .split([',', '\n', '\r'])
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(String::from)
                        .collect();
                }
                Err(_) => unreadable.push("WITTYRELAY_KEYS_FILE".into()),
            }
        }
        if let Some(p) = lookup(get, "WITTYRELAY_METRICS_TOKEN_FILE") {
            match read(&p) {
                Ok(b) => self.metrics_token = String::from_utf8_lossy(&b).trim().to_string(),
                Err(_) => unreadable.push("WITTYRELAY_METRICS_TOKEN_FILE".into()),
            }
        }
        s("WITTYRELAY_LOG_LEVEL", &mut self.log_level);
        s("WITTYRELAY_ADMIN", &mut self.admin.listen);
        l("WITTYRELAY_ADMIN_HOSTS", &mut self.admin.hosts);
        if let Some(v) = lookup(get, "WITTYRELAY_ALLOW_PRIVATE") {
            self.allow_private =
                v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes");
        }
        if let Some(v) = lookup(get, "WITTYRELAY_REGISTER_TTL") {
            match parse_go_duration(&v) {
                Ok(d) => self.register_ttl = Dur(d),
                Err(_) => {
                    bad.borrow_mut().push("WITTYRELAY_REGISTER_TTL".into());
                    self.register_ttl = Dur(Duration::ZERO);
                }
            }
        }
        let lim = &mut self.limits;
        n("WITTYRELAY_KBPS", &mut lim.kbps);
        n("WITTYRELAY_TOTAL_KBPS", &mut lim.total_kbps);
        n("WITTYRELAY_MAX_HEIGHT", &mut lim.max_height);
        n("WITTYRELAY_DATA_MIB", &mut lim.data_mib);
        n("WITTYRELAY_MINUTES", &mut lim.minutes);
        n("WITTYRELAY_SERVERS", &mut lim.servers);
        n("WITTYRELAY_CIRCUITS", &mut lim.circuits);
        n("WITTYRELAY_PER_IP", &mut lim.per_ip);
        n(
            "WITTYRELAY_REGISTER_PER_MINUTE",
            &mut lim.register_per_minute,
        );
        n("WITTYRELAY_DEVICES_PER_SERVER", &mut lim.devices_per_server);
        n("WITTYRELAY_MEMORY_MIB", &mut lim.memory_mib);
        if !unreadable.is_empty() {
            return Err(format!(
                "couldn't read the file named by {}",
                unreadable.join(", ")
            ));
        }
        let bad = bad.into_inner();
        if !bad.is_empty() {
            return Err(format!("not a number: {}", bad.join(", ")));
        }
        Ok(())
    }

    /// Refuses a configuration that would run badly or unsafely.
    pub fn check(&self) -> Result<(), String> {
        let mut errs: Vec<String> = vec![];
        if self.port < 1 || self.port > 65535 {
            errs.push(format!("port {} is not a port", self.port));
        }
        match self.access.as_str() {
            "open" => {}
            "key" => {
                if self.keys.is_empty() {
                    errs.push("access is \"key\" but no keys are set (WITTYRELAY_KEYS); make one with: wittyrelay key".into());
                }
                for k in &self.keys {
                    if k.len() < 16 {
                        errs.push("an access key is shorter than 16 characters: make one with: wittyrelay key".into());
                        break;
                    }
                    if k.to_lowercase().starts_with("change-me") {
                        errs.push("an access key is still the example's placeholder: make one with: wittyrelay key".into());
                        break;
                    }
                }
            }
            other => errs.push(format!("access must be \"open\" or \"key\", not {other:?}")),
        }
        for a in self.listen.iter().chain(self.announce.iter()) {
            if Multiaddr::from_str(a).is_err() {
                errs.push(format!("{a:?} is not a multiaddr"));
            }
        }
        let l = &self.limits;
        if l.kbps < 0 || l.total_kbps < 0 || l.max_height < 0 || l.data_mib < 0 || l.minutes < 0 {
            errs.push("limits can't be negative".into());
        }
        if l.kbps > 0 && l.kbps < 100 {
            errs.push("kbps under 100 is too slow to be any use".into());
        }
        if l.max_height != 0 && !(144..=4320).contains(&l.max_height) {
            errs.push("maxHeight should be 0 (any) or between 144 and 4320".into());
        }
        if !(1..=100000).contains(&l.servers) {
            errs.push("servers should be between 1 and 100000".into());
        }
        if !(1..=1024).contains(&l.circuits) {
            errs.push("circuits should be between 1 and 1024".into());
        }
        if l.per_ip < 1 {
            errs.push("perIP should be at least 1".into());
        }
        if l.register_per_minute < 1 {
            errs.push("registerPerMinute should be at least 1".into());
        }
        if !(1..=1024).contains(&l.devices_per_server) {
            errs.push("devicesPerServer should be between 1 and 1024".into());
        }
        if l.memory_mib < 64 || l.memory_mib > 1 << 20 {
            errs.push("memoryMiB should be at least 64".into());
        }
        let ttl = self.register_ttl.0;
        if ttl < Duration::from_secs(60) || ttl > Duration::from_secs(24 * 3600) {
            errs.push("registerTTL should be between 1m and 24h".into());
        }
        if self.name.len() > 60 || self.note.len() > 280 {
            errs.push("name is at most 60 characters and note at most 280".into());
        }
        match self.log_level.to_lowercase().as_str() {
            "" | "debug" | "info" | "warn" | "error" => {}
            _ => errs.push(format!(
                "logLevel must be debug, info, warn or error, not {:?}",
                self.log_level
            )),
        }
        if !self.admin.listen.is_empty() {
            if split_host_port(&self.admin.listen).is_none() {
                errs.push(format!(
                    "admin listen {:?} is not a host:port, such as 127.0.0.1:8081",
                    self.admin.listen
                ));
            } else if self.admin.listen == self.http {
                errs.push(
                    "the admin page needs a port of its own, not the health and metrics one".into(),
                );
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        }
    }

    /// Connections the relay holds at most: one for each server and each of its circuits, and a margin.
    pub fn conn_budget(&self) -> i64 {
        self.limits.servers * (self.limits.circuits + 1) + 64
    }

    /// How many connections one address may hold at once.
    pub fn per_address(&self) -> i64 {
        std::cmp::max(8, self.limits.per_ip * (self.limits.circuits + 1))
    }
}

/// Splits "host:port" ("[::1]:80", ":8080"); None when there is no port or too many colons.
pub fn split_host_port(s: &str) -> Option<(String, String)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        return Some((h.to_string(), p.to_string()));
    }
    let (h, p) = s.rsplit_once(':')?;
    if h.contains(':') {
        return None;
    }
    Some((h.to_string(), p.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(m: &HashMap<&str, &str>) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = m
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    fn no_files(_: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other("no such file"))
    }

    #[test]
    fn config_from_the_environment_wins_and_is_checked() {
        let e: HashMap<&str, &str> = [
            ("WITTYRELAY_ACCESS", "open"),
            ("WITTYRELAY_KBPS", "2000"),
            ("WITTYRELAY_MAX_HEIGHT", "720"),
            (
                "WITTYRELAY_ANNOUNCE",
                "/dns4/relay.example.com/udp/4001/quic-v1, /dns4/relay.example.com/tcp/4001",
            ),
        ]
        .into();
        let mut c = Config::default();
        c.from_env(&env(&e), &no_files).unwrap();
        c.check().unwrap();
        assert!(
            c.limits.kbps == 2000
                && c.limits.max_height == 720
                && c.announce.len() == 2
                && c.access == "open"
        );
        let bad = Config::default();
        assert!(
            bad.check().unwrap_err().contains("wittyrelay key"),
            "a key relay with no keys"
        );
        let mut c = Config::default();
        let e: HashMap<&str, &str> = [("WITTYRELAY_KBPS", "fast")].into();
        assert!(
            c.from_env(&env(&e), &no_files).is_err(),
            "a speed that isn't a number was taken"
        );
    }

    /// A key relay given no key never lets anyone in without one: it makes its own and keeps it.
    #[test]
    fn a_relay_given_no_key_makes_one_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let bare = Config {
            data_dir: dir.path().display().to_string(),
            ..Config::default()
        };
        let why = bare.check().unwrap_err();
        let first = with_own_key(Err((bare.clone(), why.clone()))).unwrap();
        assert!(first.access == "key" && first.keys.len() == 1 && first.keys[0].len() >= 16);
        assert_eq!(first.new_key.as_ref(), Some(&first.keys[0]));
        let again = with_own_key(Err((bare.clone(), why))).unwrap();
        assert_eq!((again.keys, again.new_key), (first.keys, None));
        // Any other fault is still a fault.
        let bad = Config { port: 0, ..bare };
        let why = bad.check().unwrap_err();
        assert!(with_own_key(Err((bad, why))).is_err());
    }

    #[test]
    fn the_example_placeholder_key_is_refused() {
        let mut c = Config::default();
        c.keys = vec!["change-me-run-wittyrelay-key".into()];
        assert!(c.check().unwrap_err().contains("placeholder"));
    }

    #[test]
    fn the_example_config_file_is_read_and_its_placeholder_key_refused() {
        let text = include_str!("../deploy/wittyrelay.example.json");
        let c = parse_file(text).unwrap();
        assert_eq!(c.keys, vec!["change-me-run-wittyrelay-key".to_string()]);
        assert!(c.check().unwrap_err().contains("placeholder"));
    }

    #[test]
    fn secrets_come_from_files() {
        let files: HashMap<&str, &str> = [
            ("/run/secrets/keys", "first-key-0123456789abcd\r\nsecond-key-0123456789abc, third-key-0123456789abcde\n\n"),
            ("/run/secrets/metric", "  metrics-token-0123  \n"),
        ]
        .into();
        let read = move |p: &str| match files.get(p) {
            Some(v) => Ok(v.as_bytes().to_vec()),
            None => Err(std::io::Error::other("no such file")),
        };
        let mut e: HashMap<&str, &str> = [
            ("WITTYRELAY_KEYS", "from-env-0123456789abcd"),
            ("WITTYRELAY_KEYS_FILE", "/run/secrets/keys"),
            ("WITTYRELAY_METRICS_TOKEN_FILE", "/run/secrets/metric"),
        ]
        .into();
        let mut c = Config::default();
        c.from_env(&env(&e), &read).unwrap();
        assert_eq!(
            c.keys.join("|"),
            "first-key-0123456789abcd|second-key-0123456789abc|third-key-0123456789abcde"
        );
        assert_eq!(c.metrics_token, "metrics-token-0123");
        c.check().unwrap();
        e.insert("WITTYRELAY_KEYS_FILE", "/nowhere");
        let mut c = Config::default();
        let err = c.from_env(&env(&e), &read).unwrap_err();
        assert!(
            err.contains("WITTYRELAY_KEYS_FILE") && !err.contains("from-env"),
            "{err}"
        );
    }

    #[test]
    fn admin_settings_are_checked_and_read_from_the_environment() {
        let mut c = Config::default();
        c.keys = vec!["a-test-access-key-0123456789".into()];
        c.admin.listen = "127.0.0.1:8081".into();
        c.check().unwrap();
        c.admin.listen = "8081".into();
        assert!(
            c.check().is_err(),
            "a port without a host part was accepted"
        );
        c.http = ":8080".into();
        c.admin.listen = ":8080".into();
        assert!(
            c.check().is_err(),
            "the admin page on the metrics port was accepted"
        );
        c.admin.listen = String::new();
        c.log_level = "loud".into();
        assert!(c.check().is_err(), "log level loud accepted");
        let e: HashMap<&str, &str> = [
            ("WITTYRELAY_ADMIN", ":8081"),
            (
                "WITTYRELAY_ADMIN_HOSTS",
                "relay.example.com, admin.example.com",
            ),
        ]
        .into();
        let mut d = Config::default();
        d.from_env(&env(&e), &no_files).unwrap();
        assert!(d.admin.listen == ":8081" && d.admin.hosts.len() == 2);
        assert!(
            Config::default().admin.listen.is_empty(),
            "the admin page is on by default"
        );
    }

    #[test]
    fn resource_limits_follow_the_configuration() {
        let mut c = Config::default();
        c.limits.servers = 32;
        assert_eq!(c.conn_budget(), 32 * 9 + 64);
        assert_eq!(c.per_address(), 36);
        let mut small = Config::default();
        small.limits.per_ip = 1;
        small.limits.circuits = 1;
        assert_eq!(
            small.per_address(),
            8,
            "fewer than libp2p's own eight per address"
        );
        c.limits.servers = 1000;
        c.limits.memory_mib = 2048;
        assert!(c.conn_budget() >= 1000 * 9);
        c.limits.memory_mib = 16;
        c.keys = vec!["a-test-access-key-0123456789".into()];
        assert!(c.check().is_err(), "16 MiB was taken as enough");
    }

    #[test]
    fn host_port_splitting() {
        assert_eq!(
            split_host_port("127.0.0.1:8081"),
            Some(("127.0.0.1".into(), "8081".into()))
        );
        assert_eq!(split_host_port(":8081"), Some(("".into(), "8081".into())));
        assert_eq!(
            split_host_port("[::1]:80"),
            Some(("::1".into(), "80".into()))
        );
        assert_eq!(split_host_port("8081"), None);
    }

    /// FuzzConfig: whatever passes the check can be started from.
    #[test]
    fn fuzz_config_what_passes_the_check_is_sane() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(512), |(file in ".{0,200}", kbps in ".{0,12}", ttl in "[0-9a-z-]{0,8}")| {
            let Ok(mut c) = parse_file(&file) else { return Ok(()) };
            c.keys = vec!["a-test-access-key-0123456789".into()];
            let e: HashMap<&str, &str> =
                [("WITTYRELAY_KBPS", kbps.as_str()), ("WITTYRELAY_REGISTER_TTL", ttl.as_str())].into();
            if c.from_env(&env(&e), &no_files).is_err() || c.check().is_err() {
                return Ok(());
            }
            prop_assert!(c.limits.servers >= 1 && c.limits.circuits >= 1 && c.limits.memory_mib >= 64);
            prop_assert!(c.conn_budget() > 0);
        });
    }
}

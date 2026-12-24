// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the admin page may change. Access, keys, addresses and tokens are not
//! among them: those stay in the file or the environment.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{Map, Value};

use crate::config::{self, Config, lookup};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub name: String,
    pub note: String,
    pub log_level: String,
    pub kbps: i64,
    pub total_kbps: i64,
    pub max_height: i64,
    pub data_mib: i64,
    pub minutes: i64,
    pub servers: i64,
    pub circuits: i64,
    pub per_ip: i64,
    pub register_per_minute: i64,
    pub devices_per_server: i64,
}

impl Settings {
    /// The part of `c` the admin page shows.
    pub fn of(c: &Config) -> Settings {
        let l = &c.limits;
        Settings {
            name: c.name.clone(),
            note: c.note.clone(),
            log_level: c.log_level.to_lowercase(),
            kbps: l.kbps,
            total_kbps: l.total_kbps,
            max_height: l.max_height,
            data_mib: l.data_mib,
            minutes: l.minutes,
            servers: l.servers,
            circuits: l.circuits,
            per_ip: l.per_ip,
            register_per_minute: l.register_per_minute,
            devices_per_server: l.devices_per_server,
        }
    }

    fn apply_to(&self, c: &mut Config) {
        c.name = self.name.clone();
        c.note = self.note.clone();
        c.log_level = self.log_level.clone();
        let l = &mut c.limits;
        l.kbps = self.kbps;
        l.total_kbps = self.total_kbps;
        l.max_height = self.max_height;
        l.data_mib = self.data_mib;
        l.minutes = self.minutes;
        l.servers = self.servers;
        l.circuits = self.circuits;
        l.per_ip = self.per_ip;
        l.register_per_minute = self.register_per_minute;
        l.devices_per_server = self.devices_per_server;
    }
}

/// The environment variable that sets each setting. One that is set wins over
/// the file, so the admin page shows it and can't change it.
pub const SETTING_ENV: [(&str, &str); 13] = [
    ("name", "WITTYRELAY_NAME"),
    ("note", "WITTYRELAY_NOTE"),
    ("logLevel", "WITTYRELAY_LOG_LEVEL"),
    ("kbps", "WITTYRELAY_KBPS"),
    ("totalKbps", "WITTYRELAY_TOTAL_KBPS"),
    ("maxHeight", "WITTYRELAY_MAX_HEIGHT"),
    ("dataMiB", "WITTYRELAY_DATA_MIB"),
    ("minutes", "WITTYRELAY_MINUTES"),
    ("servers", "WITTYRELAY_SERVERS"),
    ("circuits", "WITTYRELAY_CIRCUITS"),
    ("perIP", "WITTYRELAY_PER_IP"),
    ("registerPerMinute", "WITTYRELAY_REGISTER_PER_MINUTE"),
    ("devicesPerServer", "WITTYRELAY_DEVICES_PER_SERVER"),
];

/// Says which settings the environment sets: setting -> variable.
pub fn settings_from_env(get: &dyn Fn(&str) -> Option<String>) -> HashMap<String, String> {
    SETTING_ENV
        .iter()
        .filter(|(_, env)| lookup(get, env).is_some())
        .map(|(k, env)| (k.to_string(), env.to_string()))
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("the configuration file can't be written: {0}")]
    ReadOnly(String),
    #[error("{0}")]
    Other(String),
}

/// Checks `s` as the relay would run with it (the file, then the environment)
/// and writes it to the file at `path`, keeping everything else in the file as
/// it was. Returns the configuration the relay will have once restarted.
/// Settings the environment sets are left in the file as they were.
pub fn save_settings(
    path: &Path,
    s: &Settings,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<Config, SaveError> {
    let locked = settings_from_env(get);
    let mut raw: BTreeMap<String, Value> = BTreeMap::new();
    let mut c = Config::default();
    match std::fs::read(path) {
        Ok(b) => {
            let text = String::from_utf8_lossy(&b).to_string();
            raw = serde_json::from_str(&text)
                .map_err(|e| SaveError::Other(format!("reading {}: {e}", path.display())))?;
            c = config::parse_file(&text)
                .map_err(|e| SaveError::Other(format!("reading {}: {e}", path.display())))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(SaveError::Other(e.to_string())),
    }
    let mut s = s.clone();
    s.log_level = s.log_level.trim().to_lowercase();
    s.name = s.name.trim().to_string();
    s.note = s.note.trim().to_string();
    s.apply_to(&mut c);
    // What will run: the environment still wins.
    let mut run = c.clone();
    run.from_env(get, &|p| std::fs::read(p))
        .map_err(SaveError::Other)?;
    config::fill_own_key(&mut run);
    run.check().map_err(SaveError::Other)?;

    let set = |m: &mut BTreeMap<String, Value>, k: &str, v: Value| {
        if !locked.contains_key(k) {
            m.insert(k.to_string(), v);
        }
    };
    set(&mut raw, "name", s.name.clone().into());
    set(&mut raw, "note", s.note.clone().into());
    set(&mut raw, "logLevel", s.log_level.clone().into());
    let mut limits: BTreeMap<String, Value> = match raw.get("limits") {
        Some(Value::Object(o)) => o.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => BTreeMap::new(),
    };
    for (k, v) in [
        ("kbps", s.kbps),
        ("totalKbps", s.total_kbps),
        ("maxHeight", s.max_height),
        ("dataMiB", s.data_mib),
        ("minutes", s.minutes),
        ("servers", s.servers),
        ("circuits", s.circuits),
        ("perIP", s.per_ip),
        ("registerPerMinute", s.register_per_minute),
        ("devicesPerServer", s.devices_per_server),
    ] {
        set(&mut limits, k, v.into());
    }
    let limits: Map<String, Value> = limits.into_iter().collect();
    raw.insert("limits".into(), Value::Object(limits));
    let mut out =
        serde_json::to_string_pretty(&raw).map_err(|e| SaveError::Other(e.to_string()))?;
    out.push('\n');
    write_atomic(path, out.as_bytes())?;
    Ok(run)
}

/// Writes a file next to `path` and renames it over `path`, so a crash leaves
/// the old file or the new one, never half of one. Only its owner reads it.
pub fn write_atomic(path: &Path, b: &[u8]) -> Result<(), SaveError> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    make_private_dir(dir).map_err(|e| SaveError::ReadOnly(e.to_string()))?;
    let mut f = tempfile_in(dir).map_err(|e| SaveError::ReadOnly(e.to_string()))?;
    f.1.write_all(b)
        .map_err(|e| SaveError::Other(e.to_string()))?;
    f.1.sync_all()
        .map_err(|e| SaveError::Other(e.to_string()))?;
    drop(f.1);
    if let Err(e) = std::fs::rename(&f.0, path) {
        let _ = std::fs::remove_file(&f.0);
        return Err(SaveError::ReadOnly(e.to_string()));
    }
    Ok(())
}

pub fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

fn tempfile_in(dir: &Path) -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    for _ in 0..8 {
        let p = dir.join(format!(".wittyrelay-{}.json", crate::util::random_token(6)));
        match opts.open(&p) {
            Ok(f) => return Ok((p, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no temporary name was free"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(m: HashMap<&'static str, &'static str>) -> impl Fn(&str) -> Option<String> {
        move |k| m.get(k).map(|s| s.to_string())
    }

    #[test]
    fn save_settings_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wittyrelay.json");
        let orig = r#"{"access": "key", "keys": ["a-key-of-sixteen-chars"], "announce": ["/dns4/relay.example.com/tcp/4001"], "limits": {"kbps": 8000, "circuits": 8}}"#;
        std::fs::write(&path, orig).unwrap();
        let get = env([("WITTYRELAY_SERVERS", "40")].into());
        let mut s = Settings::of(&Config::default());
        s.kbps = 6000;
        s.servers = 99;
        s.log_level = "WARN".into();
        s.name = "  Mine  ".into();
        let run = save_settings(&path, &s, &get).unwrap();
        assert!(
            run.limits.kbps == 6000
                && run.limits.servers == 40
                && run.log_level == "warn"
                && run.name == "Mine",
            "{run:?}"
        );
        let b = std::fs::read_to_string(&path).unwrap();
        let raw: Value = serde_json::from_str(&b).unwrap();
        let limits = &raw["limits"];
        assert!(
            raw["access"] == "key"
                && !raw["keys"].is_null()
                && !raw["announce"].is_null()
                && limits["kbps"] == 6000,
            "file now: {b}"
        );
        assert!(
            limits.get("servers").is_none(),
            "a setting the environment sets was written to the file: {b}"
        );

        s.kbps = 50;
        let err = save_settings(&path, &s, &get).unwrap_err().to_string();
        assert!(err.contains("kbps"), "kbps 50 was saved: {err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            b,
            "a refused save changed the file"
        );
        let from = settings_from_env(&get);
        assert!(
            from.len() == 1 && from["servers"] == "WITTYRELAY_SERVERS",
            "from env: {from:?}"
        );
    }

    #[test]
    fn save_settings_makes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("wittyrelay.json");
        let get = env([("WITTYRELAY_ACCESS", "open")].into());
        let mut s = Settings::of(&Config::default());
        s.minutes = 60;
        save_settings(&path, &s, &get).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut c = config::parse_file(&text).unwrap();
        c.from_env(&get, &|p| std::fs::read(p)).unwrap();
        c.check().unwrap();
        assert_eq!(c.limits.minutes, 60);
    }
}

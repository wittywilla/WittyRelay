// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A relay for everybody: no codes, so it holds itself to amounts instead. Each server has so much a month at full
//! speed and is slowed after that; when the whole relay's month is used up it only introduces devices to servers, which
//! costs next to nothing, and passes no films. A server is known by its key alone, and even that is kept only as a hash
//! that changes every month.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use hmac::{Hmac, KeyInit, Mac};
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::circuit::pace::Bucket;
use crate::config::Limits;
use crate::metrics::Metrics;
use crate::protocol::{About, Standing};
use crate::puzzle;
use crate::registry::{Registration, net_of};
use crate::util::{fill_random, hex};

/// A gigabyte, as providers count them.
pub const GB: i64 = 1_000_000_000;

/// The most servers and networks a month is kept for.
const MOST_KEPT: usize = 200_000;

/// What the owner of a public relay decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Public {
    pub on: bool,
    /// What servers and people are told it is called.
    pub name: String,
    /// An e-mail address or page, for questions and to report misuse.
    pub contact: String,
    /// Where it stands, in words: "Frankfurt".
    pub region: String,
    /// Pages with the rules of use and the privacy text.
    pub rules: String,
    pub privacy: String,
    /// This computer's public address or name, when it isn't found by itself.
    pub address: String,
    /// What each server may pass on in a month at full speed, in GB.
    pub month_gb: i64,
    /// How fast it goes after that.
    pub slow_kbps: i64,
    /// What the whole relay may pass on in a month, in GB. 0: no end.
    pub total_gb: i64,
    /// What the computer costs a month, what traffic comes with it, and what each further TB costs.
    pub rent: f64,
    pub included_gb: i64,
    pub per_tb: f64,
    pub currency: String,
    /// Said to everybody who uses it.
    pub message: String,
    /// Takes no servers it hasn't seen this month.
    pub closed: bool,
    /// Serves nobody.
    pub stopped: bool,
}

impl Default for Public {
    fn default() -> Self {
        Public {
            on: false,
            name: String::new(),
            contact: String::new(),
            region: String::new(),
            rules: String::new(),
            privacy: String::new(),
            address: String::new(),
            month_gb: 10,
            slow_kbps: 500,
            total_gb: 900,
            rent: 0.0,
            included_gb: 0,
            per_tb: 0.0,
            currency: "EUR".into(),
            message: String::new(),
            closed: false,
            stopped: false,
        }
    }
}

impl Public {
    /// Refuses what would run badly.
    pub fn check(&self) -> Result<(), String> {
        if self.on && self.name.trim().is_empty() {
            return Err("Give the relay a name.".into());
        }
        if self.on && self.contact.trim().is_empty() {
            return Err(
                "People need a way to reach whoever runs it: an e-mail address or a page.".into(),
            );
        }
        for (text, most) in [
            (&self.name, 60),
            (&self.contact, 200),
            (&self.region, 60),
            (&self.rules, 200),
            (&self.privacy, 200),
            (&self.message, 280),
            (&self.currency, 8),
        ] {
            if text.chars().count() > most || text.chars().any(char::is_control) {
                return Err(format!("A text is longer than {most} characters."));
            }
        }
        for page in [&self.rules, &self.privacy] {
            if !page.is_empty() && !page.starts_with("https://") {
                return Err("The pages' addresses begin with https://".into());
            }
        }
        if !self.address.is_empty() && crate::code::Place::read(&self.address).is_none() {
            return Err(format!("{:?} is not an address or a name.", self.address));
        }
        if !(1..=100_000).contains(&self.month_gb) {
            return Err("A server's month is between 1 and 100,000 GB.".into());
        }
        if !(100..=1_000_000).contains(&self.slow_kbps) {
            return Err("The slow speed is at least 100 kbit/s.".into());
        }
        if self.total_gb < 0 || self.included_gb < 0 {
            return Err("An amount can't be negative.".into());
        }
        let money = |v: f64| v.is_finite() && (0.0..=1e6).contains(&v);
        if !money(self.rent) || !money(self.per_tb) {
            return Err("A price is a number from 0.".into());
        }
        Ok(())
    }

    /// The limits a small rented computer (1 GB of memory) can hold to for many homes.
    pub fn limits(had: &Limits) -> Limits {
        Limits {
            kbps: 4000,
            total_kbps: 200_000,
            max_height: 720,
            data_mib: 4096,
            minutes: 180,
            servers: 2000,
            circuits: 4,
            per_ip: 3,
            register_per_minute: 10,
            devices_per_server: 128,
            memory_mib: had.memory_mib.max(600),
        }
    }

    /// What a month costs that passes on `bytes`.
    pub fn cost(&self, bytes: i64) -> f64 {
        let over = (bytes as f64 - (self.included_gb * GB) as f64).max(0.0);
        self.rent + over / 1e12 * self.per_tb
    }
}

/// What was passed on this month. The salt goes with the month, so nobody can be followed from one to the next.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Month {
    month: String,
    salt: String,
    total: i64,
    servers: HashMap<String, i64>,
    networks: HashMap<String, i64>,
    /// What went through on each day.
    days: Vec<i64>,
}

impl Month {
    fn new(month: String) -> Month {
        let mut salt = [0u8; 16];
        fill_random(&mut salt);
        Month {
            month,
            salt: hex(&salt),
            ..Month::default()
        }
    }

    fn name(&self, who: &str) -> String {
        let mut h = <Hmac<Sha256> as KeyInit>::new_from_slice(self.salt.as_bytes()).expect("any");
        h.update(who.as_bytes());
        hex(&h.finalize().into_bytes()[..12])
    }

    fn server(&self, id: &PeerId) -> i64 {
        let name = self.name(&id.to_string());
        self.servers.get(&name).copied().unwrap_or(0)
    }

    fn network(&self, ip: IpAddr) -> i64 {
        let name = self.name(&net_of(ip).to_string());
        self.networks.get(&name).copied().unwrap_or(0)
    }
}

fn add(to: &mut HashMap<String, i64>, who: String, bytes: i64) {
    if to.len() < MOST_KEPT || to.contains_key(&who) {
        *to.entry(who).or_insert(0) += bytes;
    }
}

/// This month as "2026-12", and when the next begins, in Unix seconds.
fn month_of(now: SystemTime) -> (String, i64) {
    let at = time::OffsetDateTime::from(now);
    let (year, month) = (at.year(), u8::from(at.month()));
    let (next_year, next) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first = time::Month::try_from(next)
        .ok()
        .and_then(|m| time::Date::from_calendar_date(next_year, m, 1).ok())
        .map_or(0, |d| d.midnight().assume_utc().unix_timestamp());
    (format!("{year:04}-{month:02}"), first)
}

/// When this month began.
fn first_of(now: SystemTime) -> i64 {
    let date = time::OffsetDateTime::from(now).date();
    let first = date.replace_day(1).unwrap_or(date);
    first.midnight().assume_utc().unix_timestamp()
}

fn unix(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The month so far, for the owner's page.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SoFar {
    pub month: String,
    pub bytes: i64,
    /// What it comes to by the end of the month if it goes on like this.
    pub forecast: i64,
    pub cost: f64,
    pub forecast_cost: f64,
    pub servers: usize,
    /// How many of them are slowed.
    pub slowed: usize,
    /// It only introduces.
    pub introductions: bool,
    /// Each day so far.
    pub days: Vec<i64>,
    /// Days until a new month.
    pub left: i64,
}

/// A server on the owner's page.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Row {
    pub id: String,
    /// Passed on this month.
    pub bytes: i64,
    pub circuits: i64,
    pub slow: bool,
    /// It came with a code, so no amount holds it.
    pub by_code: bool,
}

/// Everything the owner's page and the command line show.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Now {
    pub set: Public,
    pub so_far: SoFar,
    /// The busiest first.
    pub rows: Vec<Row>,
    /// How many there are in all.
    pub servers: usize,
    pub blocked: Vec<String>,
    /// What a server needs to use it.
    pub code: String,
    pub places: Vec<String>,
    /// What its owner should look at, the worst first.
    pub alarms: Vec<String>,
}

/// Why a server isn't let in.
pub enum No {
    Stopped,
    Closed,
    Puzzle(puzzle::Puzzle),
}

pub struct PublicDesk {
    dir: Option<PathBuf>,
    set: RwLock<Arc<Public>>,
    month: Mutex<Month>,
    /// Each server's counter when it was last read.
    last: Mutex<HashMap<PeerId, i64>>,
    secret: [u8; 32],
    /// For tests, which have no second to spare.
    pub bits: AtomicU32,
    introductions: AtomicBool,
}

impl PublicDesk {
    /// A relay that isn't public, and keeps nothing.
    pub fn none() -> PublicDesk {
        PublicDesk {
            dir: None,
            set: RwLock::default(),
            month: Mutex::default(),
            last: Mutex::default(),
            secret: [0; 32],
            bits: AtomicU32::new(puzzle::BITS),
            introductions: AtomicBool::new(false),
        }
    }

    /// What `dir` holds. `key` is the relay's own secret key, which the puzzles are made from.
    pub fn open(dir: &str, key: &[u8]) -> Result<PublicDesk, String> {
        let dir = PathBuf::from(dir);
        let set: Public = read(&dir.join("public.json"))?.unwrap_or_default();
        // A month that can't be read isn't worth keeping a relay down for.
        let month = read(&dir.join("month.json")).ok().flatten();
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
        m.update(b"wittyrelay puzzles");
        Ok(PublicDesk {
            dir: Some(dir),
            set: RwLock::new(Arc::new(set)),
            month: Mutex::new(month.unwrap_or_default()),
            secret: m.finalize().into_bytes().into(),
            ..PublicDesk::none()
        })
    }

    pub fn get(&self) -> Arc<Public> {
        self.set.read().unwrap().clone()
    }

    pub fn on(&self) -> bool {
        self.set.read().unwrap().on
    }

    /// Takes new settings and keeps them.
    pub fn set(&self, mut new: Public) -> Result<(), String> {
        for text in [
            &mut new.name,
            &mut new.contact,
            &mut new.region,
            &mut new.rules,
            &mut new.privacy,
            &mut new.address,
            &mut new.message,
            &mut new.currency,
        ] {
            *text = text.trim().to_owned();
        }
        new.check()?;
        if let Some(dir) = &self.dir {
            write(&dir.join("public.json"), &new)?;
        }
        *self.set.write().unwrap() = Arc::new(new);
        Ok(())
    }

    /// Whether a server without a code may come. `here`: it is registered now.
    pub fn lets_in(
        &self,
        server: &PeerId,
        here: bool,
        proof: &str,
        now: SystemTime,
    ) -> Result<(), No> {
        let set = self.get();
        if set.stopped {
            return Err(No::Stopped);
        }
        let known = {
            let month = self.month.lock().unwrap();
            here || month.servers.contains_key(&month.name(&server.to_string()))
        };
        if set.closed && !known {
            return Err(No::Closed);
        }
        let (id, now, bits) = (server.to_string(), unix(now), self.bits.load(Relaxed));
        let answer = proof.parse().ok();
        if answer.is_some_and(|a| puzzle::solved(&self.secret, &id, now, bits, a)) {
            return Ok(());
        }
        Err(No::Puzzle(puzzle::Puzzle::now(
            &self.secret,
            &id,
            now,
            bits,
        )))
    }

    /// Notes that a server came, so that it is known for the rest of the month.
    pub fn came(&self, server: &PeerId, now: SystemTime) {
        let mut month = self.month.lock().unwrap();
        turn(&mut month, now);
        let name = month.name(&server.to_string());
        add(&mut month.servers, name, 0);
    }

    /// The month is used up: devices and servers are introduced, and nothing else.
    pub fn introduces_only(&self) -> bool {
        self.introductions.load(Relaxed)
    }

    /// Adds up what went through since the last time, and slows those who had their month.
    pub fn count(
        &self,
        m: &Metrics,
        servers: &HashMap<PeerId, Registration>,
        per_ip: i64,
        now: SystemTime,
    ) {
        let set = self.get();
        let mut month = self.month.lock().unwrap();
        turn(&mut month, now);
        let mut last = self.last.lock().unwrap();
        let used = m.usage.all();
        last.retain(|id, _| used.iter().any(|(p, _)| p == id));
        let today = usize::from(time::OffsetDateTime::from(now).day()) - 1;
        if month.days.len() <= today {
            month.days.resize(today + 1, 0);
        }
        let most = set.month_gb * GB;
        for (id, counter) in &used {
            let bytes = counter.bytes.load(Relaxed);
            let before = last.insert(*id, bytes).unwrap_or(0);
            // A server forgotten and back again counts from nothing.
            let new = if bytes >= before {
                bytes - before
            } else {
                bytes
            };
            month.total += new;
            if let Some(day) = month.days.get_mut(today) {
                *day += new;
            }
            let reg = servers.get(id);
            if !set.on || reg.is_some_and(|r| r.by_code) {
                counter.slow(None);
                continue;
            }
            let name = month.name(&id.to_string());
            add(&mut month.servers, name, new);
            let mut over = month.server(id) >= most;
            if let Some(reg) = reg {
                let network = month.name(&net_of(reg.ip).to_string());
                add(&mut month.networks, network, new);
                over |= month.network(reg.ip) >= most.saturating_mul(per_ip.max(1));
            }
            if !over {
                counter.slow(None);
            } else if !counter.is_slow() {
                counter.slow(Bucket::new(set.slow_kbps));
            }
        }
        let spent = set.on && set.total_gb > 0 && month.total >= set.total_gb * GB;
        self.introductions.store(spent, Relaxed);
    }

    /// Writes the month down.
    pub fn keep(&self) {
        if let Some(dir) = &self.dir
            && self.on()
        {
            let month = self.month.lock().unwrap().clone();
            let _ = write(&dir.join("month.json"), &month);
        }
    }

    /// How a server stands, for its owner.
    pub fn standing(&self, server: &PeerId, ip: IpAddr, per_ip: i64, now: SystemTime) -> Standing {
        let set = self.get();
        let month = self.month.lock().unwrap();
        let most = set.month_gb * GB;
        let current = month.month == month_of(now).0;
        let used = if current { month.server(server) } else { 0 };
        let over =
            current && (used >= most || month.network(ip) >= most.saturating_mul(per_ip.max(1)));
        Standing {
            used_mb: used / 1_000_000,
            most_mb: most / 1_000_000,
            slow_kbps: if over { set.slow_kbps } else { 0 },
            introductions: self.introduces_only(),
            until: month_of(now).1,
            message: set.message.clone(),
        }
    }

    /// What everybody is told about it. None for a relay that isn't public.
    pub fn about(&self) -> Option<About> {
        let set = self.get();
        set.on.then(|| About {
            region: set.region.clone(),
            contact: set.contact.clone(),
            rules: set.rules.clone(),
            privacy: set.privacy.clone(),
            message: set.message.clone(),
            closed: set.closed || set.stopped,
            month_gb: set.month_gb,
            introductions: self.introduces_only(),
        })
    }

    /// The month so far.
    pub fn so_far(&self, now: SystemTime) -> SoFar {
        let set = self.get();
        let month = self.month.lock().unwrap();
        let (name, next) = month_of(now);
        if month.month != name {
            return SoFar {
                month: name,
                cost: set.rent,
                forecast_cost: set.rent,
                left: (next - unix(now) as i64) / 86_400,
                ..SoFar::default()
            };
        }
        let first = first_of(now);
        let gone = (unix(now) as i64 - first).max(6 * 3600);
        let forecast = (month.total as f64 * (next - first) as f64 / gone as f64) as i64;
        // It can't pass on more than it lets itself.
        let forecast = if set.total_gb > 0 {
            forecast.min(set.total_gb * GB).max(month.total)
        } else {
            forecast
        };
        let most = set.month_gb * GB;
        SoFar {
            month: name,
            bytes: month.total,
            forecast,
            cost: set.cost(month.total),
            forecast_cost: set.cost(forecast),
            servers: month.servers.len(),
            slowed: month.servers.values().filter(|b| **b >= most).count(),
            introductions: self.introduces_only(),
            days: month.days.clone(),
            left: (next - unix(now) as i64) / 86_400,
        }
    }

    /// What `server` had passed on this month.
    pub fn used(&self, server: &PeerId) -> i64 {
        self.month.lock().unwrap().server(server)
    }
}

/// Begins a new month when there is one.
fn turn(month: &mut Month, now: SystemTime) {
    let (name, _) = month_of(now);
    if month.month != name {
        *month = Month::new(name);
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<Option<T>, String> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| format!("reading {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

fn write<T: Serialize>(path: &std::path::Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    crate::settings::write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
}

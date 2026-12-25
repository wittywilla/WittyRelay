// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Who may use the relay. A server holds a place only while registered, and a
//! device reaches a server only if that server listed it.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use libp2p::multiaddr::Protocol;
use libp2p::{Multiaddr, PeerId};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::codes::{Codes, Verdict};
use crate::config::Config;
use crate::metrics::Metrics;
use crate::protocol::{RegisterRequest, RegisterResponse};
use crate::public::{No, PublicDesk};
use crate::util::{Clock, dur_between, system_clock};

/// One server that may hold a place, and the devices it said may reach it.
pub struct Registration {
    pub name: String,
    pub ip: IpAddr,
    pub devices: HashSet<PeerId>,
    /// The keys of its open invitations.
    pub invites: HashSet<PeerId>,
    pub until: SystemTime,
    /// It came with a code or key, so a public relay's amounts aren't for it.
    pub by_code: bool,
}

/// The limits a registry works to; `Registry::apply` changes them while it runs.
#[derive(Clone)]
pub struct RegistryLimits {
    pub access_open: bool,
    pub keys: Vec<[u8; 32]>,
    pub servers: usize,
    pub per_ip: usize,
    pub devices_per_server: usize,
    pub ttl: Duration,
}

impl RegistryLimits {
    pub fn of(cfg: &Config) -> Self {
        RegistryLimits {
            access_open: cfg.access == "open",
            keys: cfg
                .keys
                .iter()
                .map(|k| Sha256::digest(k.as_bytes()).into())
                .collect(),
            servers: cfg.limits.servers as usize,
            per_ip: cfg.limits.per_ip as usize,
            devices_per_server: cfg.limits.devices_per_server as usize,
            ttl: cfg.register_ttl.0,
        }
    }
}

/// What decides whether a place or a circuit is allowed: the relay's ACL.
pub trait Acl: Send + Sync {
    fn allow_reserve(&self, peer: &PeerId, addr: Option<&Multiaddr>) -> bool;
    fn allow_connect(&self, src: &PeerId, dest: &PeerId) -> bool;
    /// `src` is there only to show an invitation, or the relay only introduces: it gets the tight limits.
    fn is_invite(&self, src: &PeerId, dest: &PeerId) -> bool;
    /// Web pages only meet this server here: the relay is for everybody, and its owner gave the server no code.
    fn pages_only_introduced(&self, dest: &PeerId) -> bool;
    /// Counts one such meeting, by where the page is and by server: whoever asks again and again hears no.
    fn page_may_meet(&self, from: Option<IpAddr>, dest: &PeerId) -> bool;
}

pub struct Registry {
    pub servers: Mutex<HashMap<PeerId, Registration>>,
    lim: RwLock<RegistryLimits>,
    tries: Window,
    /// Meetings of web pages with servers.
    meetings: Window,
    met: Window,
    blocked: Mutex<HashSet<PeerId>>,
    blocked_nets: Mutex<HashSet<IpAddr>>,
    /// Servers that were cut off and are still connected.
    parted: Mutex<Vec<PeerId>>,
    parting: tokio::sync::Notify,
    now: Clock,
    m: Arc<Metrics>,
    allow_private: bool,
    pub codes: Codes,
    pub public: PublicDesk,
}

impl Registry {
    pub fn new(cfg: &Config, m: Arc<Metrics>) -> Self {
        Self::with_clock(cfg, m, system_clock())
    }

    pub fn with_clock(cfg: &Config, m: Arc<Metrics>, now: Clock) -> Self {
        Registry {
            servers: Mutex::new(HashMap::new()),
            lim: RwLock::new(RegistryLimits::of(cfg)),
            blocked: Mutex::new(HashSet::new()),
            blocked_nets: Mutex::new(HashSet::new()),
            parted: Mutex::new(Vec::new()),
            parting: tokio::sync::Notify::new(),
            tries: Window::new(
                cfg.limits.register_per_minute as usize,
                Duration::from_secs(60),
                4096,
                now.clone(),
            ),
            meetings: Window::new(20, Duration::from_secs(3600), 1 << 16, now.clone()),
            met: Window::new(120, Duration::from_secs(3600), 1 << 16, now.clone()),
            now,
            m,
            allow_private: cfg.allow_private,
            codes: Codes::none(),
            public: PublicDesk::none(),
        }
    }

    /// Replaces the table of tries (tests: a small table).
    pub fn set_tries(&mut self, limit: usize, max_keys: usize) {
        self.tries = Window::new(limit, Duration::from_secs(60), max_keys, self.now.clone());
    }

    pub fn now(&self) -> SystemTime {
        (self.now)()
    }

    fn key_ok(&self, lim: &RegistryLimits, k: &str) -> bool {
        if lim.access_open {
            return true;
        }
        let h: [u8; 32] = Sha256::digest(k.as_bytes()).into();
        let mut ok = 0u8;
        for want in &lim.keys {
            ok |= h.ct_eq(want).unwrap_u8();
        }
        ok == 1
    }

    /// Answers a server's registration. `ip` is where it connected from.
    pub fn register(&self, server: PeerId, ip: IpAddr, req: &RegisterRequest) -> RegisterResponse {
        let refuse = |reason: &str, msg: &str| {
            self.m.refused(reason);
            RegisterResponse {
                reason: reason.into(),
                error: msg.into(),
                ..Default::default()
            }
        };
        let busy = |after: Duration| {
            let mut res = refuse("busy", "Too many registrations; try again in a minute.");
            res.retry_after_sec = after.as_secs_f64().ceil() as i64;
            res
        };
        let lim = self.lim.read().unwrap().clone();
        // Counted per network before anything else is looked at: an IPv6 network
        // hands one home a great many addresses, so they count as one (net_of).
        // Per server only once the key is right, so a stranger making up server
        // IDs can't fill the table every server's renewals are counted in.
        if let Err(after) = self.tries.allow_or(&format!("ip:{}", net_of(ip))) {
            return busy(after);
        }
        if self.blocked.lock().unwrap().contains(&server)
            || self.blocked_nets.lock().unwrap().contains(&net_of(ip))
        {
            return refuse(
                "blocked",
                "This relay's operator has stopped serving this server.",
            );
        }
        if req.v != 1 {
            return refuse("bad", "This relay speaks version 1 of the registration.");
        }
        let mut by_code = true;
        if req.key.is_empty() && self.public.on() {
            by_code = false;
            let here = self.servers.lock().unwrap().contains_key(&server);
            match self.public.lets_in(&server, here, &req.proof, (self.now)()) {
                Ok(()) => {}
                Err(No::Stopped) => {
                    return refuse("stopped", "This public relay is switched off for now.");
                }
                Err(No::Closed) => {
                    return refuse("closed", "This public relay takes no new servers for now.");
                }
                Err(No::Puzzle(puzzle)) => {
                    let mut res = refuse("puzzle", "Solve the puzzle and ask again.");
                    res.puzzle = Some(puzzle);
                    return res;
                }
            }
        } else if !self.key_ok(&lim, &req.key) {
            match self.codes.admits(&req.key, &server) {
                Verdict::In => {}
                Verdict::Full => {
                    return refuse(
                        "full",
                        "This relay code has let in as many servers as it may. Ask for a code of your own.",
                    );
                }
                Verdict::Unknown => {
                    return refuse(
                        "key",
                        "This relay code was taken back. Ask whoever runs the relay for a new one.",
                    );
                }
            }
        }
        if let Err(after) = self.tries.allow_or(&format!("id:{server}")) {
            return busy(after);
        }
        if req.devices.len() + req.invites.len() > lim.devices_per_server {
            return refuse("bad", "Too many devices listed for this relay.");
        }
        let ids = |list: &[String]| -> HashSet<PeerId> {
            let read = list.iter().filter_map(|d| d.parse::<PeerId>().ok());
            read.filter(has_ed25519_key).collect()
        };
        let (devices, invites) = (ids(&req.devices), ids(&req.invites));
        // A relay for everybody has no business knowing what somebody calls their server.
        let name = if by_code {
            clean_name(&req.name, 60)
        } else {
            String::new()
        };

        let mut servers = self.servers.lock().unwrap();
        let now = (self.now)();
        self.expire_locked(&mut servers, now);
        if !servers.contains_key(&server) {
            if servers.len() >= lim.servers {
                return refuse("full", "This relay has as many servers as it takes.");
            }
            let same = servers
                .values()
                .filter(|s| net_of(s.ip) == net_of(ip))
                .count();
            if same >= lim.per_ip {
                return refuse(
                    "full",
                    "This relay takes no more servers from your address.",
                );
            }
        }
        if let Some(u) = self.m.usage.get(&server) {
            u.blocked.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        servers.insert(
            server,
            Registration {
                name,
                ip,
                devices,
                invites,
                until: now + lim.ttl,
                by_code,
            },
        );
        let standing = (!by_code).then(|| {
            self.public.came(&server, now);
            self.public.standing(&server, ip, lim.per_ip as i64, now)
        });
        self.m
            .servers
            .store(servers.len() as i64, std::sync::atomic::Ordering::Relaxed);
        drop(servers);
        // The expiry deadline moved: whoever sleeps until it looks again.
        self.m.wake();
        RegisterResponse {
            ok: true,
            ttl_sec: lim.ttl.as_secs() as i64,
            standing,
            ..Default::default()
        }
    }

    fn expire_locked(&self, servers: &mut HashMap<PeerId, Registration>, now: SystemTime) {
        let per_ip = self.lim.read().unwrap().per_ip as i64;
        self.public.count(&self.m, servers, per_ip, now);
        servers.retain(|_, s| now <= s.until);
        self.m
            .servers
            .store(servers.len() as i64, std::sync::atomic::Ordering::Relaxed);
        self.m.usage.prune(|p| servers.contains_key(p));
    }

    /// The moment the first registration runs out, or None with nobody registered.
    pub fn next_expiry(&self) -> Option<SystemTime> {
        self.servers.lock().unwrap().values().map(|s| s.until).min()
    }

    /// Takes new limits, keys and access mode from `cfg` for every registration
    /// from now on; servers already registered stay until they expire.
    pub fn apply(&self, cfg: &Config) {
        *self.lim.write().unwrap() = RegistryLimits::of(cfg);
        self.tries
            .set_limit(cfg.limits.register_per_minute as usize);
    }

    /// Stops serving `server`: it is dropped now, refused when it registers
    /// again, and what it still has open ends. Returns whether it was newly blocked.
    pub fn block(&self, server: PeerId) -> bool {
        let new = self.blocked.lock().unwrap().insert(server);
        let mut servers = self.servers.lock().unwrap();
        servers.remove(&server);
        self.part(&[server]);
        self.m
            .servers
            .store(servers.len() as i64, std::sync::atomic::Ordering::Relaxed);
        self.m
            .usage
            .of(&server)
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        new
    }

    pub fn unblock(&self, server: &PeerId) -> bool {
        let was = self.blocked.lock().unwrap().remove(server);
        if let Some(u) = self.m.usage.get(server) {
            u.blocked.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        was
    }

    pub fn blocked(&self) -> Vec<PeerId> {
        self.blocked.lock().unwrap().iter().copied().collect()
    }

    /// Refuses every server at this address (an IPv6 home counts as one).
    pub fn block_net(&self, ip: IpAddr) {
        let net = net_of(ip);
        self.blocked_nets.lock().unwrap().insert(net);
        let there: Vec<PeerId> = {
            let servers = self.servers.lock().unwrap();
            let at = servers.iter().filter(|(_, s)| net_of(s.ip) == net);
            at.map(|(id, _)| *id).collect()
        };
        self.cut_off(&there);
    }

    pub fn unblock_net(&self, ip: &IpAddr) -> bool {
        self.blocked_nets.lock().unwrap().remove(ip)
    }

    pub fn blocked_nets(&self) -> Vec<IpAddr> {
        self.blocked_nets.lock().unwrap().iter().copied().collect()
    }

    /// Cuts off everybody who came without a code.
    pub fn stop_public(&self) {
        let there: Vec<PeerId> = {
            let servers = self.servers.lock().unwrap();
            let open = servers.iter().filter(|(_, s)| !s.by_code);
            open.map(|(id, _)| *id).collect()
        };
        self.cut_off(&there);
    }

    /// Takes the blocked set as it was kept (at start).
    pub fn set_blocked(&self, list: impl IntoIterator<Item = PeerId>) {
        *self.blocked.lock().unwrap() = list.into_iter().collect();
    }

    /// Takes a code back: the servers it let in are dropped now, and what they have open ends. `false` when there is
    /// no such code.
    pub fn take_back(&self, id: &str) -> Result<bool, String> {
        let Some(gone) = self.codes.take_back(id)? else {
            return Ok(false);
        };
        self.cut_off(&gone);
        Ok(true)
    }

    /// Takes these codes and no others from now on. Servers whose code is gone are dropped as [`Self::take_back`]
    /// drops them.
    pub fn give_codes(&self, given: Vec<crate::codes::Given>) {
        self.cut_off(&self.codes.give(given));
    }

    fn part(&self, gone: &[PeerId]) {
        self.parted.lock().unwrap().extend_from_slice(gone);
        self.parting.notify_one();
    }

    /// Waits until servers are cut off, and says which: closing the connection tells them at once.
    pub async fn parted(&self) -> Vec<PeerId> {
        loop {
            let gone = std::mem::take(&mut *self.parted.lock().unwrap());
            if !gone.is_empty() {
                return gone;
            }
            self.parting.notified().await;
        }
    }

    fn cut_off(&self, gone: &[PeerId]) {
        self.part(gone);
        let mut servers = self.servers.lock().unwrap();
        for server in gone {
            servers.remove(server);
            self.m
                .usage
                .of(server)
                .blocked
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.m
            .servers
            .store(servers.len() as i64, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many servers are registered now.
    pub fn count(&self) -> usize {
        let mut servers = self.servers.lock().unwrap();
        self.expire_locked(&mut servers, (self.now)());
        servers.len()
    }
}

impl Acl for Registry {
    /// Only a registered server holds a place.
    fn allow_reserve(&self, p: &PeerId, addr: Option<&Multiaddr>) -> bool {
        let servers = self.servers.lock().unwrap();
        let mut allowed = servers.get(p).is_some_and(|s| (self.now)() < s.until);
        if allowed && !self.allow_private {
            // Servers on private networks hold a place only when the relay says so.
            if let Some(a) = addr
                && let Some(ip) = ip_of(a)
            {
                allowed = is_public(ip);
            }
        }
        if !allowed {
            self.m.refused("reserve");
            if servers.contains_key(p) {
                self.m.usage.of(p).refused("reserve", (self.now)());
            }
        }
        allowed
    }

    /// A device reaches a server only if the server listed it.
    fn allow_connect(&self, src: &PeerId, dest: &PeerId) -> bool {
        let servers = self.servers.lock().unwrap();
        if let Some(s) = servers.get(dest)
            && (self.now)() < s.until
            && (s.devices.contains(src) || s.invites.contains(src))
        {
            return true;
        }
        self.m.refused("connect");
        if servers.contains_key(dest) {
            self.m.usage.of(dest).refused("connect", (self.now)());
        }
        false
    }

    fn is_invite(&self, src: &PeerId, dest: &PeerId) -> bool {
        let servers = self.servers.lock().unwrap();
        servers.get(dest).is_some_and(|s| {
            (s.invites.contains(src) && !s.devices.contains(src))
                || (!s.by_code && self.public.introduces_only())
        })
    }

    fn page_may_meet(&self, from: Option<IpAddr>, dest: &PeerId) -> bool {
        from.is_some_and(|ip| self.meetings.allow(&net_of(ip).to_string()))
            && self.met.allow(&dest.to_string())
    }

    fn pages_only_introduced(&self, dest: &PeerId) -> bool {
        self.public.get().on
            && self
                .servers
                .lock()
                .unwrap()
                .get(dest)
                .is_none_or(|s| !s.by_code)
    }
}

/// Whether an ID has an Ed25519 public key inside it.
pub fn has_ed25519_key(id: &PeerId) -> bool {
    let mh: &libp2p::multihash::Multihash<64> = id.as_ref();
    if mh.code() != 0 {
        return false;
    }
    libp2p::identity::PublicKey::try_decode_protobuf(mh.digest())
        .is_ok_and(|k| k.try_into_ed25519().is_ok())
}

/// Keeps a name a server sent fit for the log and the metrics: valid UTF-8, no
/// control characters or the invisible ones that turn text around, at most
/// `max` bytes, cut between characters.
pub fn clean_name(s: &str, max: usize) -> String {
    let mapped: String = s
        .chars()
        .filter_map(|r| {
            let c = r as u32;
            if c < 0x20 || c == 0x7f || (0x80..0xa0).contains(&c) {
                Some(' ')
            } else if c == 0x061c
                || c == 0x200e
                || c == 0x200f
                || (0x202a..=0x202e).contains(&c)
                || (0x2066..=0x2069).contains(&c)
                || c == 0xfeff
            {
                None
            } else {
                Some(r)
            }
        })
        .collect();
    let mut s = mapped.trim().to_string();
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s = s.trim().to_string();
    }
    s
}

/// The IP address a multiaddr starts with.
pub fn ip_of(a: &Multiaddr) -> Option<IpAddr> {
    match a.iter().next()? {
        Protocol::Ip4(i) => Some(IpAddr::V4(i)),
        Protocol::Ip6(i) => Some(unmap(i)),
        _ => None,
    }
}

fn unmap(i: Ipv6Addr) -> IpAddr {
    match i.to_ipv4_mapped() {
        Some(v4) => IpAddr::V4(v4),
        None => IpAddr::V6(i),
    }
}

/// An address not in a private, loopback, link-local or similar range.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.octets()[0] == 100 && (a.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            !(a.is_loopback()
                || a.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80)
        }
    }
}

fn mask_v6(a: Ipv6Addr, bits: u32) -> Ipv6Addr {
    let m: u128 = if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    };
    Ipv6Addr::from(u128::from(a) & m)
}

/// The network an address counts as for limits: the address itself for IPv4,
/// and its /64 for IPv6, the least one home or one server is given.
pub fn net_of(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(a) => IpAddr::V6(mask_v6(a, 64)),
    }
}

/// The address a connection counts as for the per-address limit: an IPv4
/// address, or an IPv6 /56.
pub fn conn_net_of(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(a) => IpAddr::V6(mask_v6(a, 56)),
    }
}

/// The address used for a multiaddr with no IP in it.
pub const NO_IP: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

/// Allows so many tries per key in a stretch of time, for a bounded number of
/// keys: when the table is full, new keys are refused, so filling it buys a
/// stranger nothing.
pub struct Window {
    limit: std::sync::atomic::AtomicUsize,
    span: Duration,
    max: usize,
    tries: Mutex<HashMap<String, Vec<SystemTime>>>,
    now: Clock,
}

impl Window {
    pub fn new(limit: usize, span: Duration, max_keys: usize, now: Clock) -> Self {
        Window {
            limit: limit.into(),
            span,
            max: max_keys,
            tries: Mutex::new(HashMap::new()),
            now,
        }
    }

    pub fn set_limit(&self, limit: usize) {
        self.limit
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn allow(&self, key: &str) -> bool {
        self.allow_or(key).is_ok()
    }

    /// Allowed, or how long until key's oldest try leaves the window.
    pub fn allow_or(&self, key: &str) -> Result<(), Duration> {
        let mut tries = self.tries.lock().unwrap();
        let now = (self.now)();
        if tries.len() >= self.max {
            tries.retain(|_, list| {
                !(list.is_empty() || dur_between(now, *list.last().unwrap()) >= self.span)
            });
        }
        let limit = self.limit.load(std::sync::atomic::Ordering::Relaxed);
        let known = tries.contains_key(key);
        if !known && tries.len() >= self.max {
            return Err(self.span);
        }
        let list = tries.entry(key.to_string()).or_default();
        list.retain(|t| dur_between(now, *t) < self.span);
        if list.len() >= limit {
            let after = if list.is_empty() {
                self.span
            } else {
                self.span
                    .saturating_sub(dur_between(now, list[list.len() - limit]))
            };
            return Err(after.max(Duration::from_secs(1)));
        }
        list.push(now);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use libp2p::identity::Keypair;

    pub const TEST_KEY: &str = "a-test-access-key-0123456789";

    pub fn keypair(b: u8) -> Keypair {
        Keypair::ed25519_from_bytes([b; 32]).unwrap()
    }

    pub fn id(b: u8) -> PeerId {
        keypair(b).public().to_peer_id()
    }

    pub fn test_config() -> Config {
        let mut c = Config::default();
        c.listen = vec![
            "/ip4/127.0.0.1/tcp/0".into(),
            "/ip4/127.0.0.1/udp/0/quic-v1".into(),
        ];
        c.http = String::new();
        c.allow_private = true;
        c.keys = vec![TEST_KEY.into()];
        c
    }

    pub fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;
    use std::sync::Mutex as M;

    trait Ok_ {
        fn ok_(&self) -> bool;
    }
    impl Ok_ for RegisterResponse {
        fn ok_(&self) -> bool {
            assert!(self.ok, "{self:?}");
            true
        }
    }

    fn req(key: &str, devices: Vec<String>) -> RegisterRequest {
        RegisterRequest {
            v: 1,
            key: key.into(),
            name: String::new(),
            devices,
            ..RegisterRequest::default()
        }
    }

    fn moving_clock() -> (Clock, Arc<M<SystemTime>>) {
        let t = Arc::new(M::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        ));
        let t2 = t.clone();
        (Arc::new(move || *t2.lock().unwrap()), t)
    }

    #[test]
    fn registrations_expire() {
        let (clock, t) = moving_clock();
        let reg = Registry::with_clock(&test_config(), Arc::new(Metrics::new()), clock);
        let (sid, did) = (id(2), id(3));
        let res = reg.register(
            sid,
            ip("203.0.113.9"),
            &req(TEST_KEY, vec![did.to_string()]),
        );
        assert!(res.ok, "{res:?}");
        assert!(
            reg.allow_reserve(&sid, None) && reg.allow_connect(&did, &sid),
            "registered, and refused"
        );
        assert!(
            !reg.allow_connect(&sid, &did),
            "the other way round is no registration"
        );
        *t.lock().unwrap() += Duration::from_secs(16 * 60);
        assert!(
            !reg.allow_reserve(&sid, None) && !reg.allow_connect(&did, &sid),
            "a registration nobody renewed still counts"
        );
    }

    #[test]
    fn ipv6_network_counts_as_one() {
        let mut cfg = test_config();
        cfg.access = "open".into();
        cfg.limits.register_per_minute = 3;
        cfg.limits.per_ip = 1;
        let reg = Registry::new(&cfg, Arc::new(Metrics::new()));
        for i in 0..5u8 {
            let ipv6 = ip(&format!("2001:db8:1:2::{:x}", i + 1));
            let res = reg.register(id(20 + i), ipv6, &req("", vec![]));
            if i == 0 {
                assert!(res.ok, "first server: {res:?}");
            }
            if i == 1 {
                assert!(
                    !res.ok && res.reason == "full",
                    "a second server from the same /64 past perIP 1: {res:?}"
                );
            }
            if i >= 3 {
                assert!(
                    !res.ok && res.reason == "busy",
                    "try {} from the same /64: {res:?}",
                    i + 1
                );
            }
        }
        let res = reg.register(id(40), ip("2001:db8:9:9::1"), &req("", vec![]));
        assert!(res.ok, "another network: {res:?}");
    }

    #[test]
    fn wrong_keys_dont_fill_the_server_table() {
        let mut cfg = test_config();
        cfg.limits.register_per_minute = 1_000_000;
        let mut reg = Registry::new(&cfg, Arc::new(Metrics::new()));
        reg.set_tries(1_000_000, 8);
        let a = ip("203.0.113.9");
        for i in 0..50u8 {
            reg.register(id(60 + i), a, &req("not-the-key-at-all-0000", vec![]));
        }
        let res = reg.register(id(2), ip("198.51.100.7"), &req(TEST_KEY, vec![]));
        assert!(
            res.ok,
            "a server with the key, after strangers with made-up IDs: {res:?}"
        );
    }

    #[test]
    fn busy_says_when_to_come_back() {
        let (clock, t) = moving_clock();
        let w = Window::new(3, Duration::from_secs(60), 8, clock.clone());
        for i in 0..3 {
            assert!(w.allow("ip:x"), "try {}", i + 1);
            *t.lock().unwrap() += Duration::from_secs(10);
        }
        // Tries at 0, 10 and 20 s; now 30 s: the one at 0 s leaves at 60 s.
        assert_eq!(w.allow_or("ip:x"), Err(Duration::from_secs(30)));
        *t.lock().unwrap() += Duration::from_secs(30);
        assert!(
            w.allow_or("ip:x").is_ok(),
            "not allowed once the oldest try left the window"
        );

        let mut cfg = test_config();
        cfg.access = "open".into();
        cfg.limits.register_per_minute = 1;
        let reg = Registry::with_clock(&cfg, Arc::new(Metrics::new()), clock);
        let a = ip("203.0.113.7");
        assert!(reg.register(id(50), a, &req("", vec![])).ok);
        let res = reg.register(id(50), a, &req("", vec![]));
        assert!(
            !res.ok && res.reason == "busy" && (1..=60).contains(&res.retry_after_sec),
            "{res:?}"
        );
    }

    #[test]
    fn registration_names_are_cleaned() {
        let name = format!("Home\u{202e}\x1b[31mevil\x00{}", "é".repeat(40));
        let got = clean_name(&name, 60);
        assert!(
            got.len() <= 60 && !got.contains(['\u{202e}', '\x1b', '\0']) && got.starts_with("Home"),
            "kept as {got:?}"
        );
    }

    #[test]
    fn devices_are_filtered_to_ed25519_peer_ids() {
        let reg = Registry::new(&test_config(), Arc::new(Metrics::new()));
        let dev = id(3);
        let res = reg.register(
            id(2),
            ip("203.0.113.9"),
            &req(
                TEST_KEY,
                vec![
                    dev.to_string(),
                    "not-an-id".into(),
                    "QmYyQSo1c1Ym7orWxLYvCrM2EmxFTANf8wXmmE7DWjhx5N".into(),
                ],
            ),
        );
        assert!(res.ok);
        let servers = reg.servers.lock().unwrap();
        assert_eq!(servers[&id(2)].devices.len(), 1);
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            // Whatever is sent, a registration is accepted only with the right key, version and device count.
            #[test]
            fn register_accepts_only_what_it_should(v in 0i64..3, key in prop_oneof![Just(TEST_KEY.to_string()), "[a-z0-9-]{0,30}"],
                    name in ".{0,100}", devices in proptest::collection::vec("[A-Za-z0-9]{0,60}", 0..8)) {
                let mut cfg = test_config();
                cfg.limits.register_per_minute = 1 << 30;
                cfg.limits.devices_per_server = 4;
                let reg = Registry::new(&cfg, Arc::new(Metrics::new()));
                let r = RegisterRequest { v, key: key.clone(), name, devices: devices.clone(), ..RegisterRequest::default() };
                let res = reg.register(id(2), ip("203.0.113.5"), &r);
                prop_assert_eq!(res.ok, v == 1 && key == TEST_KEY && devices.len() <= 4);
                if !res.ok {
                    prop_assert_eq!(reg.count(), 0);
                } else {
                    let servers = reg.servers.lock().unwrap();
                    let s = &servers[&id(2)];
                    prop_assert!(s.name.len() <= 60 && s.devices.len() <= devices.len());
                    for d in &s.devices { prop_assert!(has_ed25519_key(d)); }
                }
            }
        }
    }

    #[test]
    fn new_limits_and_keys_apply_to_the_next_registration() {
        let (clock, _t) = moving_clock();
        let mut cfg = test_config();
        cfg.limits.servers = 1;
        let reg = Registry::with_clock(&cfg, Arc::new(Metrics::new()), clock);
        let (a, b) = (id(2), id(3));
        assert!(
            reg.register(a, ip("203.0.113.9"), &req(TEST_KEY, vec![]))
                .ok_()
        );
        let res = reg.register(b, ip("203.0.113.10"), &req(TEST_KEY, vec![]));
        assert!(!res.ok && res.reason == "full", "{res:?}");
        let mut next = cfg.clone();
        next.limits.servers = 2;
        next.keys = vec!["a-newer-access-key-0123456789".into()];
        reg.apply(&next);
        let res = reg.register(b, ip("203.0.113.10"), &req(TEST_KEY, vec![]));
        assert!(!res.ok && res.reason == "key", "the old key: {res:?}");
        let res = reg.register(
            b,
            ip("203.0.113.10"),
            &req("a-newer-access-key-0123456789", vec![]),
        );
        assert!(res.ok, "the new key and limit: {res:?}");
        assert!(
            reg.allow_reserve(&a, None),
            "a server registered before the change keeps its place"
        );
    }

    #[test]
    fn a_blocked_server_is_dropped_refused_and_counted_out() {
        let (clock, _t) = moving_clock();
        let m = Arc::new(Metrics::new());
        let reg = Registry::with_clock(&test_config(), m.clone(), clock);
        let (s, d) = (id(2), id(3));
        assert!(
            reg.register(s, ip("203.0.113.9"), &req(TEST_KEY, vec![d.to_string()]))
                .ok_()
        );
        let used = m.usage.of(&s);
        assert!(reg.block(s));
        assert!(
            !reg.allow_reserve(&s, None) && !reg.allow_connect(&d, &s),
            "a blocked server kept its place"
        );
        assert!(used.blocked.load(std::sync::atomic::Ordering::Relaxed));
        let res = reg.register(s, ip("203.0.113.9"), &req(TEST_KEY, vec![]));
        assert!(!res.ok && res.reason == "blocked", "{res:?}");
        assert_eq!(m.servers.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(reg.unblock(&s) && reg.blocked().is_empty());
        assert!(!used.blocked.load(std::sync::atomic::Ordering::Relaxed));
        assert!(
            reg.register(s, ip("203.0.113.9"), &req(TEST_KEY, vec![]))
                .ok_()
        );
    }

    #[test]
    fn the_next_expiry_is_the_first_to_run_out_and_use_of_gone_servers_is_forgotten() {
        let (clock, t) = moving_clock();
        let m = Arc::new(Metrics::new());
        let reg = Registry::with_clock(&test_config(), m.clone(), clock);
        assert_eq!(
            reg.next_expiry(),
            None,
            "nobody registered: nothing to wait for"
        );
        let start = *t.lock().unwrap();
        assert!(
            reg.register(id(2), ip("203.0.113.9"), &req(TEST_KEY, vec![]))
                .ok_()
        );
        *t.lock().unwrap() += Duration::from_secs(60);
        assert!(
            reg.register(id(3), ip("203.0.113.10"), &req(TEST_KEY, vec![]))
                .ok_()
        );
        assert_eq!(reg.next_expiry(), Some(start + Duration::from_secs(900)));
        m.usage
            .of(&id(2))
            .bytes
            .store(5, std::sync::atomic::Ordering::Relaxed);
        *t.lock().unwrap() += Duration::from_secs(14 * 60 + 30);
        assert_eq!(reg.count(), 1);
        assert!(
            m.usage.get(&id(2)).is_none() && m.usage.get(&id(3)).is_none(),
            "use of a server that is gone, or never used, is kept"
        );
    }
}

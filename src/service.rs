// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay: a libp2p node that carries circuits for registered servers.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use futures::StreamExt;
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{NetworkBehaviour, StreamProtocol, SwarmEvent};
use libp2p::{Multiaddr, PeerId, SwarmBuilder, identify, noise, ping, tcp, yamux};
use tokio::sync::Notify;

use crate::circuit;
use crate::circuit::pace::Pacer;
use crate::code::{Place, RelayCode};
use crate::codes::Codes;
use crate::config::Config;
use crate::guard::{ConnTable, Guard};
use crate::health::{
    HEALTH_FOR, HealthCache, HealthInputs, Meter, NEW_CONN_PER_SEC, NetworkUse, busiest, health_of,
};
use crate::logring::Logger;
use crate::metrics::Metrics;
use crate::protocol::{
    Health, MAX_ANSWER, MAX_REGISTER, Offer, PROTO_INFO, PROTO_REGISTER, PROTO_RELAY,
    RegisterRequest, RegisterResponse, read_message, write_message,
};
use crate::public::{self, Public, PublicDesk};
use crate::registry::{NO_IP, Registry, ip_of, net_of};
use crate::snapshot::{Refusal, Registered, Snapshot, anon_id};
use crate::util::{since, system_clock};
use crate::{USER_AGENT, VERSION};

/// The most a registration may take, however slowly it is sent: a stream that
/// trickles is cut off then.
pub const REGISTER_WAIT: Duration = Duration::from_secs(20);

/// The behaviour in a module of its own: the derive writes a call after an event
/// that can never happen (the guard's), and the compiler says so of the derive's
/// own code, which nothing outside this module can answer for.
mod behaviour {
    #![allow(unreachable_code)]

    use super::*;

    #[derive(NetworkBehaviour)]
    pub(super) struct Behaviour {
        pub(super) guard: Guard,
        pub(super) circuit: circuit::Behaviour,
        pub(super) identify: identify::Behaviour,
        pub(super) ping: ping::Behaviour,
        pub(super) stream: libp2p_stream::Behaviour,
        pub(super) dialback: crate::dialback::Behaviour,
    }
}
use behaviour::{Behaviour, BehaviourEvent};

fn max_circuit_duration(minutes: i64) -> Duration {
    if minutes > 0 {
        Duration::from_secs(minutes as u64 * 60)
    } else {
        Duration::from_secs(7 * 24 * 3600)
    }
}

fn max_circuit_bytes(data_mib: i64) -> u64 {
    if data_mib > 0 {
        (data_mib as u64) << 20
    } else {
        1u64 << 50
    }
}

/// What one place and one circuit may hold with these settings.
pub(crate) fn circuit_limits(cfg: &Config) -> Arc<circuit::Limits> {
    let l = &cfg.limits;
    circuit::Limits::new(
        l.servers as usize,
        (l.servers * l.circuits) as usize,
        l.circuits as usize,
        max_circuit_duration(l.minutes),
        max_circuit_bytes(l.data_mib),
    )
}

/// The same for a relay that runs: circuits that are open keep what they began with.
pub(crate) fn set_circuit_limits(limits: &circuit::Limits, cfg: &Config) {
    let l = &cfg.limits;
    limits.set(
        l.servers as usize,
        (l.servers * l.circuits) as usize,
        l.circuits as usize,
        max_circuit_duration(l.minutes),
        max_circuit_bytes(l.data_mib),
    );
}

/// The servers and addresses an operator stopped serving, kept in `blocked.json`.
fn read_blocked(dir: &str) -> Result<(Vec<PeerId>, Vec<IpAddr>), String> {
    match std::fs::read(Path::new(dir).join("blocked.json")) {
        Ok(b) => {
            let list: Vec<String> = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
            Ok((
                list.iter().filter_map(|s| s.parse().ok()).collect(),
                list.iter().filter_map(|s| s.parse().ok()).collect(),
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((vec![], vec![])),
        Err(e) => Err(e.to_string()),
    }
}

fn write_blocked(dir: &str, registry: &Registry) -> Result<(), String> {
    let mut names: Vec<String> = registry.blocked().iter().map(|p| p.to_string()).collect();
    names.extend(registry.blocked_nets().iter().map(ToString::to_string));
    names.sort();
    let text = serde_json::to_string_pretty(&names).map_err(|e| e.to_string())?;
    crate::settings::write_atomic(&Path::new(dir).join("blocked.json"), text.as_bytes())
        .map_err(|e| e.to_string())
}

/// How often the bandwidth is read while circuits are open.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);

/// Sleeps until `at`, or for ever without one.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// The relay's housekeeping, which needs no timer while nothing is held: the
/// bandwidth is read every few seconds only while a circuit is open, and
/// registrations are dropped at the moment the first one runs out. With
/// nothing registered and nothing open the task sleeps until something happens
/// (`Metrics::wake`) and the process does no work at all.
pub async fn upkeep(m: Arc<Metrics>, registry: Arc<Registry>, bw: Arc<Meter>) {
    use tokio::time::Instant;
    let mut wake = m.subscribe();
    let mut sample_at: Option<Instant> = None;
    let mut ticks = 0u64;
    loop {
        if m.circuits.load(Relaxed) > 0 {
            if sample_at.is_none() {
                bw.rebase(m.bytes.load(Relaxed), registry.now());
                sample_at = Some(Instant::now() + SAMPLE_EVERY);
            }
        } else if sample_at.is_none() {
            bw.rest();
        }
        // Not sooner than half a second: a clock that disagrees must not spin this.
        let expire_at = registry.next_expiry().map(|t| {
            let left = t.duration_since(registry.now()).unwrap_or_default();
            Instant::now() + left.max(Duration::from_millis(500))
        });
        tokio::select! {
            r = wake.changed() => {
                if r.is_err() {
                    return;
                }
            }
            _ = until(sample_at) => {
                m.wakeups.fetch_add(1, Relaxed);
                bw.sample(m.bytes.load(Relaxed), registry.now());
                ticks += 1;
                // What each server used this month, every half a minute, and written down every five.
                if registry.public.on() && (ticks.is_multiple_of(6) || m.circuits.load(Relaxed) == 0) {
                    registry.count();
                    if ticks.is_multiple_of(60) {
                        registry.public.keep();
                    }
                }
                sample_at = if m.circuits.load(Relaxed) > 0 {
                    Some(Instant::now() + SAMPLE_EVERY)
                } else {
                    bw.rest();
                    None
                };
            }
            _ = until(expire_at) => {
                m.wakeups.fetch_add(1, Relaxed);
                registry.count();
            }
        }
    }
}

/// What a configuration allows, as servers are told it.
pub fn offer_of(cfg: &Config) -> Offer {
    let l = &cfg.limits;
    Offer {
        v: 1,
        software: format!("WittyRelay {VERSION}"),
        name: cfg.name.clone(),
        note: cfg.note.clone(),
        access: cfg.access.clone(),
        kbps: l.kbps,
        total_kbps: l.total_kbps,
        max_height: l.max_height,
        data_mib: l.data_mib,
        minutes: l.minutes,
        servers: l.servers,
        circuits: l.circuits,
        health: None,
        web: String::new(),
        public: None,
    }
}

/// The limits a relay for everybody needs, where its owner set none; and back.
fn fit(cfg: &mut Config, public: &Public) {
    let own = crate::config::Limits::default();
    let wide = Public::limits(&own);
    if public.on && cfg.limits == own {
        cfg.limits = wide;
    } else if !public.on && cfg.limits == wide {
        cfg.limits = own;
    }
}

/// The port when none was chosen: 443, which every network lets out, or 4001 where this computer already uses 443
/// (a web server) or doesn't let this program have it.
fn free_port() -> i64 {
    let free = |p: u16| {
        std::net::TcpListener::bind(("0.0.0.0", p)).is_ok()
            && std::net::UdpSocket::bind(("0.0.0.0", p)).is_ok()
    };
    if free(443) { 443 } else { 4001 }
}

/// The port found free on the first start, and the same one ever after: the codes given out name it.
fn kept_port(dir: &str) -> i64 {
    let path = Path::new(dir).join("port");
    if let Some(port) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| t.trim().parse::<u16>().ok())
    {
        return port.into();
    }
    let port = free_port();
    // Not kept: it is looked for again the next time.
    let _ = crate::settings::make_private_dir(Path::new(dir));
    let _ = crate::settings::write_atomic(&path, format!("{port}\n").as_bytes());
    port
}

/// Reads the relay's identity from `dir`, making one the first time. The
/// relay's ID, which servers pin, is the public half: keep the file. The file
/// is the base64 of a 32-byte Ed25519 seed and a newline.
pub fn load_key(dir: &str) -> Result<Keypair, String> {
    let path = Path::new(dir).join("identity.key");
    let b64 = base64::engine::general_purpose::STANDARD;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            crate::util::fill_random(&mut seed);
            crate::settings::make_private_dir(Path::new(dir)).map_err(|e| e.to_string())?;
            let enc = format!("{}\n", b64.encode(seed));
            write_private(&path, enc.as_bytes())
                .map_err(|e| format!("keeping the relay's key in {dir}: {e}"))?;
            enc
        }
        Err(e) => return Err(e.to_string()),
    };
    let not_key = || format!("{} isn't a relay key", path.display());
    let seed = b64.decode(text.trim()).map_err(|_| not_key())?;
    if seed.len() != 32 {
        return Err(not_key());
    }
    Keypair::ed25519_from_bytes(seed).map_err(|_| not_key())
}

fn write_private(path: &Path, b: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)?.write_all(b)
}

/// The relay's id as a string, for the `id` command.
pub fn id_of(key: &Keypair) -> String {
    key.public().to_peer_id().to_string()
}

/// Everything the relay's parts share.
pub struct Core {
    cfg: RwLock<Arc<Config>>,
    pub log: Logger,
    pub id: PeerId,
    /// The hash of the certificate browsers know it by.
    web_hash: String,
    pub m: Arc<Metrics>,
    pub registry: Arc<Registry>,
    pub table: Arc<ConnTable>,
    pub bw: Arc<Meter>,
    pub hc: HealthCache,
    /// The parts a reload reaches into: what circuits and streams are held to.
    circuit_limits: Arc<circuit::Limits>,
    pacer: Pacer,
    listen: Mutex<Vec<Multiaddr>>,
    /// Where others find it.
    places: Mutex<Vec<Place>>,
    /// It has looked where it is since it started.
    looked: AtomicBool,
    ready: AtomicBool,
    stop: Notify,
    look_again: Notify,
}

/// A running relay.
#[derive(Clone)]
pub struct Relay {
    pub core: Arc<Core>,
    done: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

pub fn short(id: &str) -> String {
    if id.len() > 8 {
        id[id.len() - 8..].to_string()
    } else {
        id.to_string()
    }
}

impl Relay {
    /// Starts the relay with `key` as its identity. Needs a running Tokio runtime.
    pub fn start(cfg: Config, key: Keypair, log: Logger) -> Result<Relay, String> {
        cfg.check()?;
        let mut cfg = cfg;
        if cfg.port == 0 {
            cfg.port = kept_port(&cfg.data_dir);
        }
        let secure = crate::tls::transport(&key)?;
        let (web, share, _) = crate::web::transport(&key)?;
        let web_hash = crate::web::certhash(&key)?;
        let secret = key.derive_secret(b"wittyrelay public").unwrap_or([0; 32]);
        let m = Arc::new(Metrics::new());
        let mut registry = Registry::with_clock(&cfg, m.clone(), system_clock());
        registry.codes = Codes::open(&cfg.data_dir)?;
        if cfg.for_everybody {
            registry.public = PublicDesk::open(&cfg.data_dir, &secret)?;
            fit(&mut cfg, &registry.public.get());
        }
        if let Some(key) = cfg.first_key {
            registry.codes.first(key)?;
        }
        let registry = Arc::new(registry);
        let table = ConnTable::new(&cfg);
        let id = key.public().to_peer_id();

        let listen: Vec<String> = if cfg.listen.is_empty() {
            let p = cfg.port;
            vec![
                format!("/ip4/0.0.0.0/udp/{p}/quic-v1"),
                format!("/ip6/::/udp/{p}/quic-v1"),
                format!("/ip4/0.0.0.0/udp/{p}/webrtc-direct"),
                format!("/ip6/::/udp/{p}/webrtc-direct"),
                format!("/ip4/0.0.0.0/tcp/{p}/tls"),
                format!("/ip6/::/tcp/{p}/tls"),
            ]
        } else {
            cfg.listen.clone()
        };

        let l = &cfg.limits;
        let circuit_limits = circuit_limits(&cfg);
        let pacer = Pacer::new(l.kbps, l.total_kbps, m.clone(), cfg.tap.clone());
        let ccfg = circuit::Config {
            reservation_duration: Duration::from_secs(3600),
            limits: circuit_limits.clone(),
            acl: registry.clone(),
            metrics: m.clone(),
            pacer: pacer.clone(),
        };
        let mut circ = circuit::Behaviour::new(id, ccfg);
        // A relay is somewhere everyone can reach, by definition: it needs no telling.
        circ.set_status(Some(circuit::Status::Enable));
        let streams = libp2p_stream::Behaviour::new();
        let mut control = streams.new_control();
        let behaviour = Behaviour {
            guard: Guard::new(table.clone()),
            circuit: circ,
            identify: identify::Behaviour::new(
                identify::Config::new("ipfs/0.1.0".into(), key.public())
                    .with_agent_version(USER_AGENT.into()),
            ),
            ping: ping::Behaviour::default(),
            stream: streams,
            dialback: crate::dialback::Behaviour::default(),
        };
        let mut swarm = SwarmBuilder::with_existing_identity(key)
            .with_tokio()
            .with_tcp(
                tcp::Config::default(),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(|e| e.to_string())?
            .with_other_transport(|key| crate::quic::transport(key, Some(share)))
            .unwrap_or_else(|e| match e {})
            .with_other_transport(|_| secure)
            .unwrap_or_else(|e| match e {})
            .with_other_transport(|_| web)
            .unwrap_or_else(|e| match e {})
            .with_behaviour(|_| behaviour)
            .unwrap_or_else(|e| match e {})
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
            .build();
        for a in &listen {
            let addr: Multiaddr = a.parse().map_err(|_| format!("{a:?} is not a multiaddr"))?;
            swarm.listen_on(addr).map_err(|e| e.to_string())?;
        }
        for a in &cfg.announce {
            let addr: Multiaddr = a.parse().map_err(|_| format!("{a:?} is not a multiaddr"))?;
            swarm.add_external_address(addr);
        }

        match read_blocked(&cfg.data_dir) {
            Ok((list, nets)) => {
                registry.set_blocked(list);
                nets.into_iter().for_each(|ip| registry.block_net(ip));
            }
            Err(e) => return Err(format!("the list of blocked servers can't be read: {e}")),
        }

        let core = Arc::new(Core {
            cfg: RwLock::new(Arc::new(cfg)),
            log,
            id,
            web_hash,
            m,
            registry,
            table,
            bw: Arc::new(Meter::default()),
            circuit_limits,
            pacer,
            hc: HealthCache::default(),
            listen: Mutex::new(vec![]),
            places: Mutex::new(vec![]),
            looked: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            stop: Notify::new(),
            look_again: Notify::new(),
        });

        let mut info_in = control
            .accept(StreamProtocol::new(PROTO_INFO))
            .map_err(|e| e.to_string())?;
        let mut register_in = control
            .accept(StreamProtocol::new(PROTO_REGISTER))
            .map_err(|e| e.to_string())?;
        let mut relay_in = control
            .accept(StreamProtocol::new(PROTO_RELAY))
            .map_err(|e| e.to_string())?;

        let c = core.clone();
        let task = tokio::spawn(async move {
            // Housekeeping has its own task, and timers only while something needs one.
            let upkeep = tokio::spawn(upkeep(c.m.clone(), c.registry.clone(), c.bw.clone()));
            let (told, mut found) = tokio::sync::mpsc::channel(1);
            let look = tokio::spawn(look_around(c.clone(), told));
            loop {
                tokio::select! {
                    Some(addrs) = found.recv() => {
                        for a in addrs {
                            swarm.add_external_address(a);
                        }
                    }
                    _ = c.stop.notified() => break,
                    gone = c.registry.parted() => {
                        for server in gone {
                            let _ = swarm.disconnect_peer_id(server);
                        }
                    }
                    ev = swarm.select_next_some() => c.on_event(&mut swarm, ev),
                    Some((_, mut s)) = info_in.next() => {
                        let offer = c.current_offer();
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(10), write_message(&mut s, &offer, MAX_ANSWER)).await;
                            let _ = futures::AsyncWriteExt::close(&mut s).await;
                        });
                    }
                    Some((peer, s)) = register_in.next() => {
                        let c2 = c.clone();
                        tokio::spawn(async move { c2.handle_register(peer, s).await });
                    }
                    Some((_, mut s)) = relay_in.next() => {
                        tokio::spawn(async move { let _ = futures::AsyncWriteExt::close(&mut s).await; });
                    }
                }
            }
            upkeep.abort();
            look.abort();
            c.registry.count();
            c.registry.public.keep();
        });

        let r = Relay {
            core: core.clone(),
            done: Arc::new(Mutex::new(Some(task))),
        };
        let cfg = core.cfg();
        let l = &cfg.limits;
        core.log.info(
            "WittyRelay started",
            &[
                ("version", VERSION),
                ("id", &core.id.to_string()),
                ("access", &cfg.access),
                ("kbps", &l.kbps.to_string()),
                ("totalKbps", &l.total_kbps.to_string()),
                ("maxHeight", &l.max_height.to_string()),
                ("dataMiB", &l.data_mib.to_string()),
                ("minutes", &l.minutes.to_string()),
                ("servers", &l.servers.to_string()),
                ("circuits", &l.circuits.to_string()),
            ],
        );
        Ok(r)
    }

    pub fn id(&self) -> String {
        self.core.id.to_string()
    }
    pub fn peer_id(&self) -> PeerId {
        self.core.id
    }
    pub fn ready(&self) -> bool {
        self.core.ready()
    }
    pub fn addrs(&self) -> Vec<String> {
        self.core.addrs()
    }
    /// Where the relay listens, with no ID on the end (tests dial these).
    pub fn listen_addrs(&self) -> Vec<Multiaddr> {
        self.core.listen.lock().unwrap().clone()
    }
    pub fn health(&self) -> Health {
        self.core.health()
    }
    pub fn current_offer(&self) -> Offer {
        self.core.current_offer()
    }
    pub fn snapshot(&self) -> Snapshot {
        self.core.snapshot()
    }

    /// Stops the relay: its ports are free when this returns.
    pub async fn close(&self) {
        self.core.stop.notify_one();
        let t = self.done.lock().unwrap().take();
        if let Some(t) = t {
            let _ = t.await;
        }
    }
}

/// Finds out where this relay is, once it listens, and says so to those who connect.
async fn look_around(core: Arc<Core>, tell: tokio::sync::mpsc::Sender<Vec<Multiaddr>>) {
    loop {
        look_once(&core, &tell).await;
        // Its owner said where it is.
        core.look_again.notified().await;
    }
}

async fn look_once(core: &Core, tell: &tokio::sync::mpsc::Sender<Vec<Multiaddr>>) {
    // The cards' addresses come in one after the other, at once.
    for _ in 0..100 {
        if core.ready() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let cfg = core.cfg();
    let own: Vec<IpAddr> = core
        .listen
        .lock()
        .unwrap()
        .iter()
        .filter_map(ip_of)
        .collect();
    let said = core.registry.public.get().address.clone();
    let address = if said.is_empty() {
        cfg.address.clone()
    } else {
        vec![said]
    };
    let places = crate::whereami::places(&address, &own).await;
    if places.is_empty() && !cfg.allow_private && cfg.announce.is_empty() {
        core.log.warn(
            "this computer's public address isn't known; set it with WITTYRELAY_ADDRESS=203.0.113.5 (or its name)",
            &[],
        );
    }
    if cfg.announce.is_empty() {
        let addrs = core
            .code_with([0; 16], places.clone())
            .addrs()
            .into_iter()
            .filter_map(|a| {
                let at: Multiaddr = a.parse().ok()?;
                Some(
                    at.iter()
                        .filter(|p| !matches!(p, Protocol::P2p(_)))
                        .collect::<Multiaddr>(),
                )
            });
        let _ = tell.send(addrs.collect()).await;
    }
    *core.places.lock().unwrap() = places;
    core.looked.store(true, Relaxed);
}

fn port_u16(port: i64) -> u16 {
    u16::try_from(port).unwrap_or(443)
}

impl Core {
    /// Where others find this relay. Empty while it isn't known.
    pub fn places(&self) -> Vec<Place> {
        self.places.lock().unwrap().clone()
    }

    /// Waits until the relay has looked where it is, which it does right after it starts.
    pub async fn has_looked(&self) {
        for _ in 0..200 {
            if self.looked.load(Relaxed) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A relay code as text, with its ID: the one asked for, or the first.
    pub fn code(&self, id: Option<&str>) -> Result<(String, String), String> {
        let (id, key) = self
            .registry
            .codes
            .key(id)
            .ok_or("There is no code with that name. See: wittyrelay codes")?;
        let places = self.places();
        if places.is_empty() {
            return Err("This computer's public address isn't known. Find it on your provider's page, then run the \
                        install line again with it at the end, such as: sh -s -- 203.0.113.5"
                .into());
        }
        Ok((id, self.code_with(key, places).text()))
    }

    fn code_with(&self, key: [u8; 16], places: Vec<Place>) -> RelayCode {
        // This relay's key is Ed25519: see `load_key`.
        let relay = crate::code::relay_of(&self.id.to_string()).unwrap_or_default();
        RelayCode {
            relay,
            key,
            port: port_u16(self.cfg().port),
            places,
        }
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// What the relay runs with now.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    /// Takes the limits, access keys, name, note, registration lifetime and
    /// metrics token of `new` while the relay runs. Circuits and registrations
    /// already open keep what they began with; the next ones are held to the
    /// new. Ports, addresses and the data folder need a restart and are ignored.
    pub fn apply(&self, new: &Config) -> Result<Arc<Config>, String> {
        new.check()?;
        let mut next = (*self.cfg()).clone();
        next.limits = new.limits.clone();
        next.access = new.access.clone();
        next.keys = new.keys.clone();
        next.name = new.name.clone();
        next.note = new.note.clone();
        next.register_ttl = new.register_ttl;
        next.metrics_token = new.metrics_token.clone();
        next.log_level = new.log_level.clone();
        fit(&mut next, &self.registry.public.get());
        next.check()?;
        let l = next.limits.clone();
        self.registry.apply(&next);
        self.table.apply(&next);
        self.pacer.set(l.kbps, l.total_kbps);
        set_circuit_limits(&self.circuit_limits, &next);
        let next = Arc::new(next);
        *self.cfg.write().unwrap() = next.clone();
        // What servers are told was said once: it is asked for again at the next renewal.
        *self.hc.inner.lock().unwrap() = None;
        self.log.info(
            "limits reloaded",
            &[
                ("kbps", &l.kbps.to_string()),
                ("totalKbps", &l.total_kbps.to_string()),
                ("servers", &l.servers.to_string()),
                ("circuits", &l.circuits.to_string()),
            ],
        );
        Ok(next)
    }

    /// Takes what the owner of a public relay decided, at once.
    pub fn set_public(&self, new: Public) -> Result<(), String> {
        let was = self.registry.public.get();
        self.registry.public.set(new)?;
        let now = self.registry.public.get();
        self.apply(&self.cfg())?;
        if now.stopped || !now.on {
            self.registry.stop_public();
        }
        if was.address != now.address {
            self.look_again.notify_one();
        }
        self.registry.count();
        self.log.info(
            "public relay settings changed",
            &[
                ("on", &now.on.to_string()),
                ("closed", &now.closed.to_string()),
                ("stopped", &now.stopped.to_string()),
            ],
        );
        Ok(())
    }

    /// Everything its owner wants to know about a relay for everybody.
    pub fn public_now(&self) -> public::Now {
        self.registry.count();
        let desk = &self.registry.public;
        let set = desk.get();
        let so_far = desk.so_far(self.registry.now());
        let mut rows: Vec<public::Row> = {
            let servers = self.registry.servers.lock().unwrap();
            let rows = servers.iter().map(|(id, reg)| {
                let used = self.m.usage.get(id);
                public::Row {
                    id: id.to_string(),
                    bytes: desk.used(id),
                    circuits: used.as_ref().map_or(0, |u| u.circuits.load(Relaxed)),
                    slow: used.is_some_and(|u| u.is_slow()),
                    by_code: reg.by_code,
                }
            });
            rows.collect()
        };
        let servers = rows.len();
        rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));
        rows.truncate(100);
        let mut blocked: Vec<String> = self
            .registry
            .blocked()
            .iter()
            .map(ToString::to_string)
            .collect();
        blocked.extend(self.registry.blocked_nets().iter().map(ToString::to_string));
        blocked.sort();
        let places: Vec<String> = self.places().iter().map(ToString::to_string).collect();
        let mut alarms = vec![];
        let mut alarm = |yes: bool, what: &str| {
            if yes {
                alarms.push(what.to_owned());
            }
        };
        let most = set.total_gb * public::GB;
        let limited = most > 0;
        alarm(!self.ready(), "It isn't listening. Look at Health.");
        alarm(
            places.is_empty(),
            "Its address isn't known, so nobody can find it. Write it below.",
        );
        alarm(
            so_far.introductions,
            "This month's amount is used up. It only introduces devices to servers until the next month begins.",
        );
        alarm(
            limited && !so_far.introductions && so_far.bytes >= most / 10 * 8,
            "More than 80% of this month's amount is used.",
        );
        alarm(
            limited && so_far.bytes < most / 10 * 8 && so_far.forecast >= most,
            "At this rate this month's amount is used up before the month is over.",
        );
        alarm(
            self.health().state == "full",
            "It is full: new servers are sent away, or films are slow.",
        );
        alarm(
            set.rules.is_empty() || set.privacy.is_empty(),
            "People can't read its rules or what happens with their data yet. Give the addresses of both pages below.",
        );
        public::Now {
            code: self.public_code().unwrap_or_default(),
            set: (*set).clone(),
            so_far,
            rows,
            servers,
            blocked,
            places,
            alarms,
        }
    }

    /// The code of a relay for everybody: where it is, and no key.
    pub fn public_code(&self) -> Option<String> {
        let places = self.places();
        (self.registry.public.on() && !places.is_empty())
            .then(|| self.code_with([0; 16], places).text())
    }

    /// Refuses a server by its whole ID, or every server at an address.
    pub fn block_named(&self, who: &str) -> Result<(), String> {
        let who = who.trim();
        if let Ok(peer) = who.parse::<PeerId>() {
            self.registry.block(peer);
        } else if let Ok(ip) = who.parse::<IpAddr>() {
            self.registry.block_net(ip);
        } else {
            return Err("That is neither a server's ID nor an address.".into());
        }
        write_blocked(&self.cfg().data_dir, &self.registry)
    }

    /// Where a registered server connects from.
    pub fn address_of(&self, who: &str) -> Option<IpAddr> {
        let id = who.trim().parse::<PeerId>().ok()?;
        self.registry
            .servers
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| net_of(s.ip))
    }

    /// The other way round.
    pub fn unblock_named(&self, who: &str) -> Result<(), String> {
        let gone = match (who.parse::<PeerId>(), who.parse::<IpAddr>()) {
            (Ok(peer), _) => self.registry.unblock(&peer),
            (_, Ok(ip)) => self.registry.unblock_net(&ip),
            _ => false,
        };
        if !gone {
            return Err("That isn't on the list.".into());
        }
        write_blocked(&self.cfg().data_dir, &self.registry)
    }

    /// Stops serving the registered server the admin page calls `anon`, or
    /// serves a blocked one again. The list is kept in the data folder.
    pub fn block(&self, anon: &str, block: bool) -> Result<(), String> {
        let found = if block {
            self.registry
                .servers
                .lock()
                .unwrap()
                .keys()
                .find(|p| anon_id(&p.to_string()) == anon)
                .copied()
        } else {
            self.registry
                .blocked()
                .into_iter()
                .find(|p| anon_id(&p.to_string()) == anon)
        };
        let Some(peer) = found else {
            return Err("no such server".into());
        };
        if block {
            self.registry.block(peer);
        } else {
            self.registry.unblock(&peer);
        }
        write_blocked(&self.cfg().data_dir, &self.registry)
            .map_err(|e| format!("the list of blocked servers can't be kept: {e}"))?;
        self.log.info(
            if block {
                "server blocked"
            } else {
                "server unblocked"
            },
            &[("server", &short(&peer.to_string()))],
        );
        Ok(())
    }

    pub fn addrs(&self) -> Vec<String> {
        let id = self.id.to_string();
        let cfg = self.cfg();
        let base: Vec<Multiaddr> = if cfg.announce.is_empty() {
            let places = self.places();
            if !places.is_empty() {
                return self.code_with([0; 16], places).addrs();
            }
            self.listen.lock().unwrap().clone()
        } else {
            cfg.announce.iter().filter_map(|a| a.parse().ok()).collect()
        };
        base.into_iter()
            .filter(|a| !ip_of(a).is_some_and(|ip| ip.is_loopback()))
            .map(|a| format!("{a}/p2p/{id}"))
            .collect()
    }

    fn on_event(&self, swarm: &mut libp2p::Swarm<Behaviour>, ev: SwarmEvent<BehaviourEvent>) {
        match ev {
            SwarmEvent::NewListenAddr { address, .. } => {
                if self.cfg().announce.is_empty() {
                    swarm.add_external_address(address.clone());
                }
                let mut l = self.listen.lock().unwrap();
                l.push(address);
                self.ready.store(true, Relaxed);
            }
            SwarmEvent::ExpiredListenAddr { address, .. } => {
                let mut l = self.listen.lock().unwrap();
                l.retain(|a| *a != address);
                self.ready.store(!l.is_empty(), Relaxed);
                if self.cfg().announce.is_empty() {
                    swarm.remove_external_address(&address);
                }
            }
            SwarmEvent::ListenerClosed { addresses, .. } => {
                let mut l = self.listen.lock().unwrap();
                l.retain(|a| !addresses.contains(a));
                self.ready.store(!l.is_empty(), Relaxed);
            }
            SwarmEvent::Behaviour(BehaviourEvent::Circuit(
                circuit::Event::CircuitReqAccepted { .. },
            )) => {
                self.log.debug("circuit opened", &[]);
            }
            _ => {}
        }
    }

    async fn handle_register(self: Arc<Self>, peer: PeerId, mut s: libp2p_stream::Stream) {
        let wait = self.cfg().register_wait.unwrap_or(REGISTER_WAIT);
        let ip = self.table.ip_of_peer(&peer).unwrap_or(NO_IP);
        let started = tokio::time::Instant::now();
        let read = tokio::time::timeout(
            wait,
            read_message::<_, RegisterRequest>(&mut s, MAX_REGISTER),
        )
        .await;
        let mut devices = 0;
        let mut res = match read {
            Ok(Ok(req)) => {
                devices = req.devices.len();
                self.registry.register(peer, ip, &req)
            }
            _ => {
                self.m.refused("bad");
                RegisterResponse {
                    reason: "bad".into(),
                    error: "That isn't a registration this relay understands.".into(),
                    ..Default::default()
                }
            }
        };
        res.offer = self.current_offer();
        // A relay for everybody writes nothing down that points at anybody.
        let who = if self.registry.public.on() {
            "-".into()
        } else {
            short(&peer.to_string())
        };
        if res.ok {
            self.m.registered.fetch_add(1, Relaxed);
            self.log.debug(
                "server registered",
                &[("server", &who), ("devices", &devices.to_string())],
            );
        } else {
            self.log.info(
                "registration refused",
                &[("server", &who), ("reason", &res.reason)],
            );
        }
        let left = wait.saturating_sub(started.elapsed());
        let _ = tokio::time::timeout(left, write_message(&mut s, &res, MAX_ANSWER)).await;
        let _ = futures::AsyncWriteExt::close(&mut s).await;
    }

    /// Health, kept for a moment: counting connections for every ask would let
    /// a stranger make the relay do that work as fast as they can ask.
    pub fn health(&self) -> Health {
        let mut g = self.hc.inner.lock().unwrap();
        let now = SystemTime::now();
        match &*g {
            Some((h, at)) if since(now, *at) < HEALTH_FOR.as_secs_f64() => h.clone(),
            _ => {
                let h = self.health_with(self.table.open());
                *g = Some((h.clone(), now));
                h
            }
        }
    }

    /// Forgets the kept health (tests).
    pub fn forget_health(&self) {
        *self.hc.inner.lock().unwrap() = None;
    }

    pub fn health_with(&self, conns: i64) -> Health {
        health_of(
            &self.cfg(),
            &HealthInputs {
                servers: self.m.servers.load(Relaxed),
                circuits: self.m.circuits.load(Relaxed),
                conns,
                bps: self.bw.bps.load(Relaxed),
                ready: self.ready(),
            },
        )
    }

    /// The offer with the relay's health now.
    pub fn current_offer(&self) -> Offer {
        let mut o = offer_of(&self.cfg());
        o.health = Some(self.health());
        o.web = self.web_hash.clone();
        o.public = self.registry.public.about();
        if o.public.is_some() {
            o.name = self.registry.public.get().name.clone();
        }
        o
    }

    fn network_use(&self, per_conn: &HashMap<IpAddr, i64>) -> NetworkUse {
        let cfg = self.cfg();
        let l = &cfg.limits;
        let n = cfg.per_address();
        let mut per_server: HashMap<IpAddr, i64> = HashMap::new();
        {
            let servers = self.registry.servers.lock().unwrap();
            let now = self.registry.now();
            for s in servers.values() {
                if now <= s.until {
                    *per_server.entry(net_of(s.ip)).or_insert(0) += 1;
                }
            }
        }
        let (with_servers, busiest_servers, servers_at_max) = busiest(&per_server, l.per_ip);
        let (with_conns, busiest_conns, conns_at_max) = busiest(per_conn, n);
        NetworkUse {
            servers_max: l.per_ip,
            with_servers,
            busiest_servers,
            servers_at_max,
            conns_max: n,
            with_conns,
            busiest_conns,
            conns_at_max,
            register_per_minute: l.register_per_minute,
            new_conn_burst: n,
            new_conn_per_sec: NEW_CONN_PER_SEC,
        }
    }

    /// Reads the counters and the registry.
    pub fn snapshot(&self) -> Snapshot {
        let m = &self.m;
        let (conns, per) = self.table.use_now();
        let mut registered = vec![];
        {
            let servers = self.registry.servers.lock().unwrap();
            let now = self.registry.now();
            for (id, reg) in servers.iter() {
                if now > reg.until {
                    continue;
                }
                let used = m.usage.get(id);
                registered.push(Registered {
                    id: anon_id(&id.to_string()),
                    devices: reg.devices.len() as i64,
                    until: reg.until,
                    bytes: used.as_ref().map_or(0, |u| u.bytes.load(Relaxed)),
                    circuits: used.as_ref().map_or(0, |u| u.circuits.load(Relaxed)),
                    last_refusal: used
                        .and_then(|u| u.last_refusal())
                        .map(|(reason, at)| Refusal { reason, at }),
                });
            }
        }
        registered.sort_by(|a, b| a.id.cmp(&b.id));
        let networks = self.network_use(&per);
        let health = self.health_with(conns.open);
        Snapshot {
            version: VERSION.into(),
            id: self.id.to_string(),
            ready: self.ready(),
            started: m.start,
            addrs: self.addrs(),
            port: self.cfg().port,
            offer: offer_of(&self.cfg()),
            servers: m.servers.load(Relaxed),
            reservations: m.reservations.load(Relaxed),
            circuits: m.circuits.load(Relaxed),
            circuits_total: m.circuits_all.load(Relaxed),
            bytes_total: m.bytes.load(Relaxed),
            registrations: m.registered.load(Relaxed),
            refused: m.refusals(),
            registered,
            blocked: {
                let mut b: Vec<String> = self
                    .registry
                    .blocked()
                    .iter()
                    .map(|p| anon_id(&p.to_string()))
                    .collect();
                b.sort();
                b
            },
            health,
            conns,
            networks,
            bps: self.bw.bps.load(Relaxed),
        }
    }

    /// The health and connection counts for /metrics.
    pub fn write_health(&self, w: &mut String) {
        use std::fmt::Write;
        let h = self.health();
        let (u, _) = self.table.use_now();
        let _ = write!(
            w,
            "# HELP wittyrelay_load_percent The fullest of servers, connections and bandwidth, rounded to 10.\n# TYPE wittyrelay_load_percent gauge\nwittyrelay_load_percent {}\n",
            h.load
        );
        let _ = write!(
            w,
            "# HELP wittyrelay_connections Connections open now, servers' and devices'.\n# TYPE wittyrelay_connections gauge\nwittyrelay_connections {}\n",
            u.open
        );
        let _ = write!(
            w,
            "# HELP wittyrelay_bandwidth_bits Bandwidth now, bits a second, both ways.\n# TYPE wittyrelay_bandwidth_bits gauge\nwittyrelay_bandwidth_bits {}\n",
            self.bw.bps.load(Relaxed)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::RegisterRequest;
    use crate::registry::testutil::*;
    use std::sync::Mutex as M;

    struct Rig {
        m: Arc<Metrics>,
        reg: Arc<Registry>,
        bw: Arc<Meter>,
        clock: Arc<M<SystemTime>>,
        job: tokio::task::JoinHandle<()>,
    }

    /// The housekeeping task on a stopped tokio clock and a registry clock that
    /// move together, only as the test moves them.
    fn rig() -> Rig {
        let clock = Arc::new(M::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        ));
        let c2 = clock.clone();
        let m = Arc::new(Metrics::new());
        let reg = Arc::new(Registry::with_clock(
            &test_config(),
            m.clone(),
            Arc::new(move || *c2.lock().unwrap()),
        ));
        let bw = Arc::new(Meter::default());
        let job = tokio::spawn(upkeep(m.clone(), reg.clone(), bw.clone()));
        Rig {
            m,
            reg,
            bw,
            clock,
            job,
        }
    }

    impl Rig {
        async fn pass(&self, secs: u64) {
            *self.clock.lock().unwrap() += Duration::from_secs(secs);
            tokio::time::advance(Duration::from_secs(secs)).await;
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        }
        fn wakeups(&self) -> i64 {
            self.m.wakeups.load(Relaxed)
        }
    }

    fn register(r: &Rig, b: u8) {
        let res = r.reg.register(
            id(b),
            ip("203.0.113.9"),
            &RegisterRequest {
                proof: String::new(),
                v: 1,
                key: TEST_KEY.into(),
                name: String::new(),
                devices: vec![],
                invites: vec![],
            },
        );
        assert!(res.ok, "{res:?}");
    }

    /// Idle means zero: nothing registered and nothing open, and a day passes
    /// with not one timer firing.
    #[tokio::test(start_paused = true)]
    async fn an_idle_relay_wakes_for_nothing() {
        let r = rig();
        r.pass(0).await;
        for _ in 0..24 {
            r.pass(3600).await;
        }
        assert_eq!(r.wakeups(), 0, "a timer fired in a day with nothing held");
        assert!(!r.job.is_finished());
        let mut text = String::new();
        r.m.write(&mut text);
        assert!(text.contains("wittyrelay_timer_wakeups_total 0"));
    }

    /// A registration arms exactly one timer, for the moment it runs out; after
    /// that the relay is idle again.
    #[tokio::test(start_paused = true)]
    async fn a_registration_is_dropped_at_its_deadline_and_then_nothing_runs() {
        let r = rig();
        r.pass(0).await;
        register(&r, 2);
        r.pass(0).await;
        assert_eq!(r.m.servers.load(Relaxed), 1);
        r.pass(15 * 60 - 1).await;
        assert_eq!(r.wakeups(), 0, "woke before the registration ran out");
        r.pass(2).await;
        assert_eq!(r.wakeups(), 1, "one wakeup, at the deadline");
        assert_eq!(
            r.m.servers.load(Relaxed),
            0,
            "the expired server is still counted"
        );
        for _ in 0..24 {
            r.pass(3600).await;
        }
        assert_eq!(r.wakeups(), 1, "nothing more fired after it");
    }

    /// A renewal moves the deadline, and the earlier one passes with no wakeup.
    #[tokio::test(start_paused = true)]
    async fn a_renewal_moves_the_deadline() {
        let r = rig();
        register(&r, 2);
        r.pass(10 * 60).await;
        register(&r, 2);
        r.pass(10 * 60).await;
        assert_eq!(r.wakeups(), 0, "woke at the first registration's deadline");
        assert_eq!(r.reg.count(), 1);
        r.pass(6 * 60).await;
        assert_eq!(r.wakeups(), 1);
        assert_eq!(r.m.servers.load(Relaxed), 0);
    }

    /// The bandwidth is read every five seconds only while a circuit is open,
    /// and reads nothing, and shows none, once the last one has closed.
    #[tokio::test(start_paused = true)]
    async fn bandwidth_is_read_only_while_a_circuit_is_open() {
        let r = rig();
        r.pass(3600).await;
        assert_eq!(r.wakeups(), 0);
        r.m.circuits.store(1, Relaxed);
        r.m.wake();
        r.pass(0).await;
        r.pass(4).await;
        assert_eq!(r.wakeups(), 0, "four seconds in: not yet");
        r.m.bytes.store(625_000, Relaxed); // 5 Mbit in five seconds
        r.pass(1).await;
        assert_eq!(r.wakeups(), 1, "five seconds in");
        assert_eq!(
            r.bw.bps.load(Relaxed),
            500_000,
            "smoothed with the 0 before it: half of 1 Mbit/s"
        );
        r.pass(5).await;
        assert_eq!(r.wakeups(), 2);
        r.m.circuits.store(0, Relaxed);
        r.pass(5).await;
        assert_eq!(
            r.wakeups(),
            3,
            "the reading that finds none open is the last"
        );
        assert_eq!(r.bw.bps.load(Relaxed), 0, "no circuit open, no bandwidth");
        for _ in 0..24 {
            r.pass(3600).await;
        }
        assert_eq!(r.wakeups(), 3, "an idle day took no readings");
    }
}

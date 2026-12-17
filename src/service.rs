// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay: a libp2p node that carries circuits for registered servers.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use futures::StreamExt;
use libp2p::identity::Keypair;
use libp2p::swarm::{NetworkBehaviour, StreamProtocol, SwarmEvent};
use libp2p::{Multiaddr, PeerId, SwarmBuilder, identify, noise, ping, tcp, yamux};
use tokio::sync::Notify;

use crate::circuit;
use crate::circuit::pace::Pacer;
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
use crate::registry::{NO_IP, Registry, ip_of, net_of};
use crate::snapshot::{Registered, Snapshot, anon_id};
use crate::util::{since, system_clock};
use crate::{USER_AGENT, VERSION};

/// The most a registration may take, however slowly it is sent: a stream that
/// trickles is cut off then.
pub const REGISTER_WAIT: Duration = Duration::from_secs(20);

#[derive(NetworkBehaviour)]
struct Behaviour {
    guard: Guard,
    circuit: circuit::Behaviour,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    stream: libp2p_stream::Behaviour,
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
    }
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
    pub cfg: Config,
    pub log: Logger,
    pub id: PeerId,
    pub m: Arc<Metrics>,
    pub registry: Arc<Registry>,
    pub table: Arc<ConnTable>,
    pub bw: Meter,
    pub hc: HealthCache,
    pub offer: Offer,
    listen: Mutex<Vec<Multiaddr>>,
    ready: AtomicBool,
    stop: Notify,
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
        let m = Arc::new(Metrics::new());
        let registry = Arc::new(Registry::with_clock(&cfg, m.clone(), system_clock()));
        let table = ConnTable::new(&cfg);
        let id = key.public().to_peer_id();

        let listen: Vec<String> = if cfg.listen.is_empty() {
            let p = cfg.port;
            vec![
                format!("/ip4/0.0.0.0/udp/{p}/quic-v1"),
                format!("/ip6/::/udp/{p}/quic-v1"),
                format!("/ip4/0.0.0.0/tcp/{p}"),
                format!("/ip6/::/tcp/{p}"),
            ]
        } else {
            cfg.listen.clone()
        };

        let l = &cfg.limits;
        let (minutes, data) = (l.minutes, l.data_mib);
        let max_circuit_duration = if minutes > 0 {
            Duration::from_secs(minutes as u64 * 60)
        } else {
            Duration::from_secs(7 * 24 * 3600)
        };
        let max_circuit_bytes = if data > 0 {
            (data as u64) << 20
        } else {
            1u64 << 50
        };
        let ccfg = circuit::Config {
            max_reservations: l.servers as usize,
            reservation_duration: Duration::from_secs(3600),
            max_circuits: (l.servers * l.circuits) as usize,
            max_circuits_per_peer: l.circuits as usize,
            max_circuit_duration,
            max_circuit_bytes,
            acl: registry.clone(),
            metrics: m.clone(),
            pacer: Pacer::new(l.kbps, l.total_kbps, m.clone(), cfg.tap.clone()),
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
        };
        let mut swarm = SwarmBuilder::with_existing_identity(key)
            .with_tokio()
            .with_tcp(
                tcp::Config::default(),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(|e| e.to_string())?
            .with_quic()
            .with_behaviour(|_| behaviour)
            .map_err(|e| e.to_string())?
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

        let core = Arc::new(Core {
            offer: offer_of(&cfg),
            cfg,
            log,
            id,
            m,
            registry,
            table,
            bw: Meter::default(),
            hc: HealthCache::default(),
            listen: Mutex::new(vec![]),
            ready: AtomicBool::new(false),
            stop: Notify::new(),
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
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            c.bw.sample(c.m.bytes.load(Relaxed), SystemTime::now());
            let mut i = 0u64;
            loop {
                tokio::select! {
                    _ = c.stop.notified() => break,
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
                    _ = tick.tick() => {
                        i += 1;
                        c.bw.sample(c.m.bytes.load(Relaxed), SystemTime::now());
                        if i.is_multiple_of(6) {
                            c.registry.count();
                        }
                    }
                }
            }
        });

        let r = Relay {
            core: core.clone(),
            done: Arc::new(Mutex::new(Some(task))),
        };
        let l = &core.cfg.limits;
        core.log.info(
            "WittyRelay started",
            &[
                ("version", VERSION),
                ("id", &core.id.to_string()),
                ("access", &core.cfg.access),
                ("kbps", &l.kbps.to_string()),
                ("totalKbps", &l.total_kbps.to_string()),
                ("maxHeight", &l.max_height.to_string()),
                ("dataMiB", &l.data_mib.to_string()),
                ("minutes", &l.minutes.to_string()),
                ("servers", &l.servers.to_string()),
                ("circuits", &l.circuits.to_string()),
            ],
        );
        if core.cfg.announce.is_empty() && !core.cfg.allow_private {
            core.log.warn(
                "no public address is set (WITTYRELAY_ANNOUNCE); servers are told what this machine finds, which behind NAT or in Docker is usually a private one",
                &[],
            );
        }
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

impl Core {
    pub fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    pub fn addrs(&self) -> Vec<String> {
        let id = self.id.to_string();
        let base: Vec<Multiaddr> = if self.cfg.announce.is_empty() {
            self.listen.lock().unwrap().clone()
        } else {
            self.cfg
                .announce
                .iter()
                .filter_map(|a| a.parse().ok())
                .collect()
        };
        base.into_iter()
            .filter(|a| !ip_of(a).is_some_and(|ip| ip.is_loopback()))
            .map(|a| format!("{a}/p2p/{id}"))
            .collect()
    }

    fn on_event(&self, swarm: &mut libp2p::Swarm<Behaviour>, ev: SwarmEvent<BehaviourEvent>) {
        match ev {
            SwarmEvent::NewListenAddr { address, .. } => {
                if self.cfg.announce.is_empty() {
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
                if self.cfg.announce.is_empty() {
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

    async fn handle_register(self: Arc<Self>, peer: PeerId, mut s: libp2p::Stream) {
        let wait = self.cfg.register_wait.unwrap_or(REGISTER_WAIT);
        let ip = self.table.ip_of_peer(&peer).unwrap_or(NO_IP);
        let started = tokio::time::Instant::now();
        let read = tokio::time::timeout(
            wait,
            read_message::<_, RegisterRequest>(&mut s, MAX_REGISTER),
        )
        .await;
        let mut req_info = (String::new(), 0usize);
        let mut res = match read {
            Ok(Ok(req)) => {
                req_info = (req.name.clone(), req.devices.len());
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
        let who = short(&peer.to_string());
        let from = ip.to_string();
        if res.ok {
            self.m.registered.fetch_add(1, Relaxed);
            self.log.debug(
                "server registered",
                &[
                    ("server", &who),
                    ("name", &req_info.0),
                    ("devices", &req_info.1.to_string()),
                    ("from", &from),
                ],
            );
        } else {
            self.log.info(
                "registration refused",
                &[("server", &who), ("reason", &res.reason), ("from", &from)],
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
            &self.cfg,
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
        let mut o = self.offer.clone();
        o.health = Some(self.health());
        o
    }

    fn network_use(&self, per_conn: &HashMap<IpAddr, i64>) -> NetworkUse {
        let l = &self.cfg.limits;
        let n = self.cfg.per_address();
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
                registered.push(Registered {
                    id: anon_id(&id.to_string()),
                    devices: reg.devices.len() as i64,
                    until: reg.until,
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
            port: self.cfg.port,
            offer: self.offer.clone(),
            servers: m.servers.load(Relaxed),
            reservations: m.reservations.load(Relaxed),
            circuits: m.circuits.load(Relaxed),
            circuits_total: m.circuits_all.load(Relaxed),
            bytes_total: m.bytes.load(Relaxed),
            registrations: m.registered.load(Relaxed),
            refused: m.refusals(),
            registered,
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

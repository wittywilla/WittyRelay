// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay inside another program's node: every WittyMediaServer has one, over the connection and port it has
//! anyway. The program puts [`circuit::Behaviour`] into its own swarm and hands the streams of the two protocols here;
//! who may use it, how fast and how much is decided here, as in the relay that runs alone. The codes that let servers
//! in are the program's to keep.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use libp2p::PeerId;

use crate::circuit::{self, pace::Pacer};
use crate::codes::{Codes, Given, Joined};
use crate::config::{Config, Limits};
use crate::health::Meter;
use crate::metrics::Metrics;
use crate::protocol::{
    MAX_ANSWER, MAX_REGISTER, Offer, RegisterRequest, RegisterResponse, read_message, write_message,
};
use crate::registry::{NO_IP, Registry};
use crate::service::{REGISTER_WAIT, circuit_limits, offer_of, set_circuit_limits, upkeep};
use crate::util::system_clock;

/// How many of the last things that happened are remembered.
const REMEMBERED: usize = 50;

pub struct Desk {
    web: String,
    cfg: Mutex<Config>,
    m: Arc<Metrics>,
    registry: Arc<Registry>,
    bw: Arc<Meter>,
    limits: Arc<circuit::Limits>,
    pacer: Pacer,
    happened: Mutex<VecDeque<Happened>>,
    /// Called when a server came, went or was refused.
    changed: Box<dyn Fn() + Send + Sync>,
}

/// How much the relay is used now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub circuits: i64,
    /// Everything it has passed on since it started, in bytes.
    pub bytes: i64,
    /// Now, in bits a second.
    pub bps: i64,
    pub servers: Vec<Guest>,
}

/// A server that is registered now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guest {
    pub id: PeerId,
    /// What it calls itself.
    pub name: String,
    pub circuits: i64,
    pub bytes: i64,
}

/// A server that came for the first time since the start, or was turned away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Happened {
    pub at: SystemTime,
    pub server: PeerId,
    pub name: String,
    /// Why it was turned away: `key`, `full`, `busy` or `bad`. Empty when it came in.
    pub refused: String,
}

/// What the program tells the relay it holds.
pub struct Opening {
    /// What servers are told it is called.
    pub name: String,
    /// The hash of the certificate browsers know the node by; empty when none come in.
    pub web: String,
    pub limits: Limits,
    /// Take servers on private networks too (tests).
    pub allow_private: bool,
    /// Told which server came in with which code.
    pub joined: Joined,
    /// Called when a server came, went or was refused.
    pub changed: Box<dyn Fn() + Send + Sync>,
}

impl Desk {
    /// The desk, and the behaviour for the swarm of the node `me`. It lets nobody in until it is given codes, and
    /// offers itself on the node's connections only once [`circuit::Behaviour::set_status`] says so.
    pub fn open(me: PeerId, with: Opening) -> Result<(Arc<Desk>, circuit::Behaviour), String> {
        let cfg = Config {
            name: with.name,
            limits: with.limits,
            allow_private: with.allow_private,
            ..Config::default()
        };
        cfg.check()?;
        let m = Arc::new(Metrics::new());
        let mut registry = Registry::with_clock(&cfg, m.clone(), system_clock());
        registry.codes = Codes::told(with.joined);
        let registry = Arc::new(registry);
        let limits = circuit_limits(&cfg);
        let l = &cfg.limits;
        let pacer = Pacer::new(l.kbps, l.total_kbps, m.clone(), cfg.tap.clone());
        let mut behaviour = circuit::Behaviour::new(
            me,
            circuit::Config {
                reservation_duration: Duration::from_secs(3600),
                limits: limits.clone(),
                acl: registry.clone(),
                metrics: m.clone(),
                pacer: pacer.clone(),
            },
        );
        behaviour.set_status(Some(circuit::Status::Disable));
        let desk = Desk {
            cfg: Mutex::new(cfg),
            m,
            registry,
            web: with.web,
            bw: Arc::default(),
            limits,
            pacer,
            happened: Mutex::default(),
            changed: with.changed,
        };
        Ok((Arc::new(desk), behaviour))
    }

    /// The housekeeping; it sleeps while nobody uses the relay.
    pub async fn keep(self: Arc<Self>) {
        upkeep(self.m.clone(), self.registry.clone(), self.bw.clone()).await;
    }

    /// Waits until servers are cut off, and says which. Whoever runs the node closes their connections, which tells
    /// them at once.
    pub async fn parted(&self) -> Vec<PeerId> {
        self.registry.parted().await
    }

    /// Takes a registration from a stream of [`crate::protocol::PROTO_REGISTER`]. `ip` is where it came from.
    pub async fn register(
        &self,
        peer: PeerId,
        ip: Option<IpAddr>,
        mut stream: libp2p_stream::Stream,
    ) {
        let talk = async {
            let read = read_message::<_, RegisterRequest>(&mut stream, MAX_REGISTER).await;
            let mut answer = match read {
                Ok(request) => {
                    let ip = ip.unwrap_or(NO_IP);
                    let answer = self.registry.register(peer, ip, &request);
                    self.note(peer, &request.name, &answer);
                    answer
                }
                Err(_) => RegisterResponse {
                    reason: "bad".into(),
                    error: "That isn't a registration this relay understands.".into(),
                    ..Default::default()
                },
            };
            answer.offer = self.offer();
            let _ = write_message(&mut stream, &answer, MAX_ANSWER).await;
            let _ = futures::AsyncWriteExt::close(&mut stream).await;
        };
        let _ = tokio::time::timeout(REGISTER_WAIT, talk).await;
    }

    /// Remembers a server that came or was turned away: once, not at each of its renewals.
    fn note(&self, server: PeerId, name: &str, answer: &RegisterResponse) {
        let refused = if answer.ok {
            String::new()
        } else {
            answer.reason.clone()
        };
        let mut list = self.happened.lock().unwrap();
        let last = list.iter_mut().rev().find(|h| h.server == server);
        if let Some(last) = last.filter(|h| h.refused == refused) {
            if !answer.ok {
                last.at = SystemTime::now();
            }
            return;
        }
        if list.len() >= REMEMBERED {
            list.pop_front();
        }
        list.push_back(Happened {
            at: SystemTime::now(),
            server,
            name: crate::registry::clean_name(name, 60),
            refused,
        });
        drop(list);
        (self.changed)();
    }

    /// Answers a stream of [`crate::protocol::PROTO_INFO`]: what the relay allows.
    pub async fn info(&self, mut stream: libp2p_stream::Stream) {
        let offer = self.offer();
        let answer = write_message(&mut stream, &offer, MAX_ANSWER);
        let _ = tokio::time::timeout(Duration::from_secs(10), answer).await;
        let _ = futures::AsyncWriteExt::close(&mut stream).await;
    }

    pub fn offer(&self) -> Offer {
        Offer {
            web: self.web.clone(),
            ..offer_of(&self.cfg.lock().unwrap())
        }
    }

    /// Another name and other limits, from now on; what is open keeps those it began with.
    pub fn limit(&self, name: &str, limits: &Limits) -> Result<(), String> {
        let mut cfg = self.cfg.lock().unwrap();
        let next = Config {
            name: name.to_owned(),
            limits: limits.clone(),
            ..cfg.clone()
        };
        if next == *cfg {
            return Ok(());
        }
        next.check()?;
        self.registry.apply(&next);
        self.pacer.set(next.limits.kbps, next.limits.total_kbps);
        set_circuit_limits(&self.limits, &next);
        *cfg = next;
        Ok(())
    }

    /// Lets in whoever has one of these codes, and nobody else. Who came with a code that isn't among them any more is
    /// cut off now.
    pub fn give_codes(&self, codes: Vec<Given>) {
        self.registry.give_codes(codes);
        (self.changed)();
    }

    pub fn used(&self) -> Used {
        let mut servers: Vec<Guest> = {
            let now = self.registry.now();
            let list = self.registry.servers.lock().unwrap();
            let here = list.iter().filter(|(_, r)| now <= r.until);
            here.map(|(id, r)| {
                let used = self.m.usage.get(id);
                Guest {
                    id: *id,
                    name: r.name.clone(),
                    circuits: used.as_ref().map_or(0, |u| u.circuits.load(Relaxed)),
                    bytes: used.as_ref().map_or(0, |u| u.bytes.load(Relaxed)),
                }
            })
            .collect()
        };
        servers.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Used {
            circuits: self.m.circuits.load(Relaxed),
            bytes: self.m.bytes.load(Relaxed),
            bps: self.bw.bps.load(Relaxed),
            servers,
        }
    }

    /// The last things that happened, the newest first.
    pub fn happened(&self) -> Vec<Happened> {
        self.happened
            .lock()
            .unwrap()
            .iter()
            .rev()
            .cloned()
            .collect()
    }
}

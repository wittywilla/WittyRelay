// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors
#![allow(dead_code)]
// The derive below writes a call after an event that can never happen.
#![allow(unreachable_code)]

//! Everything here runs on 127.0.0.1: a relay, a "server" and "devices" that
//! are plain libp2p nodes speaking what WittyMediaServer speaks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::oneshot;
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{NetworkBehaviour, StreamProtocol, SwarmEvent};
use libp2p::{Multiaddr, PeerId, SwarmBuilder, noise, relay, tcp, yamux};
use tokio::sync::mpsc;
use wittyrelay::config::Config;
use wittyrelay::logring::{LogRing, Logger};
use wittyrelay::protocol::*;
use wittyrelay::service::Relay;

pub const TEST_KEY: &str = "a-test-access-key-0123456789";
pub const ECHO: &str = "/test/echo";

pub fn keypair(b: u8) -> Keypair {
    Keypair::ed25519_from_bytes([b; 32]).unwrap()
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

pub async fn start_relay(cfg: Config) -> Relay {
    let log = Logger::discard(Arc::new(LogRing::new(50)));
    let r = Relay::start(cfg, keypair(1), log).expect("the relay starts");
    for _ in 0..200 {
        if r.ready() && r.listen_addrs().len() >= 2 {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the relay never listened");
}

/// The relay's TCP address with its ID.
pub fn tcp_addr(r: &Relay) -> Multiaddr {
    let a = r
        .listen_addrs()
        .into_iter()
        .find(|a| a.iter().any(|p| matches!(p, Protocol::Tcp(_))))
        .expect("a tcp address");
    a.with(Protocol::P2p(r.peer_id()))
}

pub fn quic_addr(r: &Relay) -> Multiaddr {
    let a = r
        .listen_addrs()
        .into_iter()
        .find(|a| a.iter().any(|p| matches!(p, Protocol::QuicV1)))
        .expect("a quic address");
    a.with(Protocol::P2p(r.peer_id()))
}

#[derive(NetworkBehaviour)]
struct NodeBehaviour {
    relay_client: relay::client::Behaviour,
    stream: libp2p_stream::Behaviour,
}

enum Cmd {
    Dial(Multiaddr, PeerId, oneshot::Sender<Result<(), String>>),
    Reserve(Multiaddr, oneshot::Sender<Result<(), String>>),
}

/// A plain libp2p node, driven from a task.
pub struct Node {
    pub id: PeerId,
    pub control: libp2p_stream::Control,
    cmd: mpsc::UnboundedSender<Cmd>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn node(b: u8) -> Node {
    let key = keypair(b);
    let id = key.public().to_peer_id();
    let streams = libp2p_stream::Behaviour::new();
    let control = streams.new_control();
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .unwrap()
        .with_relay_client(noise::Config::new, yamux::Config::default)
        .unwrap()
        .with_behaviour(|_, relay_client| NodeBehaviour {
            relay_client,
            stream: streams,
        })
        .unwrap()
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(120)))
        .build();
    swarm
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let task = tokio::spawn(async move {
        let mut dials: HashMap<PeerId, Vec<oneshot::Sender<Result<(), String>>>> = HashMap::new();
        let mut reserving: HashMap<
            libp2p::core::transport::ListenerId,
            oneshot::Sender<Result<(), String>>,
        > = HashMap::new();
        loop {
            tokio::select! {
                Some(c) = rx.recv() => match c {
                    Cmd::Dial(addr, peer, reply) => {
                        if swarm.is_connected(&peer) { let _ = reply.send(Ok(())); continue; }
                        match swarm.dial(addr) {
                            Ok(()) => dials.entry(peer).or_default().push(reply),
                            Err(e) => { let _ = reply.send(Err(e.to_string())); }
                        }
                    }
                    Cmd::Reserve(addr, reply) => match swarm.listen_on(addr.with(Protocol::P2pCircuit)) {
                        Ok(id) => { reserving.insert(id, reply); }
                        Err(e) => { let _ = reply.send(Err(e.to_string())); }
                    },
                },
                ev = swarm.select_next_some() => match ev {
                    SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                        for r in dials.remove(&peer_id).unwrap_or_default() { let _ = r.send(Ok(())); }
                    }
                    SwarmEvent::OutgoingConnectionError { peer_id: Some(p), error, .. } => {
                        for r in dials.remove(&p).unwrap_or_default() { let _ = r.send(Err(error.to_string())); }
                    }
                    SwarmEvent::Behaviour(NodeBehaviourEvent::RelayClient(relay::client::Event::ReservationReqAccepted { .. })) => {
                        for (_, r) in reserving.drain() { let _ = r.send(Ok(())); }
                    }
                    SwarmEvent::ListenerClosed { listener_id, reason, .. } => {
                        if let Some(r) = reserving.remove(&listener_id) {
                            let _ = r.send(Err(format!("{reason:?}")));
                        }
                    }
                    _ => {}
                }
            }
        }
    });
    Node {
        id,
        control,
        cmd: tx,
        task,
    }
}

impl Node {
    pub async fn dial(&self, addr: Multiaddr, peer: PeerId) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(Cmd::Dial(addr, peer, tx)).unwrap();
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(r)) => r,
            _ => Err("no answer".into()),
        }
    }

    pub async fn connect(&self, r: &Relay) {
        self.dial(tcp_addr(r), r.peer_id())
            .await
            .expect("connected to the relay");
    }

    /// Holds a place on the relay.
    pub async fn reserve(&self, r: &Relay) -> Result<(), String> {
        self.connect(r).await;
        self.reserve_at(tcp_addr(r)).await
    }

    /// Holds a place on the relay at `addr` (ending in /p2p/<its ID>), already connected to.
    pub async fn reserve_at(&self, addr: Multiaddr) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(Cmd::Reserve(addr, tx)).unwrap();
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(r)) => r,
            _ => Err("no answer".into()),
        }
    }

    pub fn serve_echo(&self) {
        let mut c = self.control.clone();
        let mut inc = c.accept(StreamProtocol::new(ECHO)).unwrap();
        tokio::spawn(async move {
            while let Some((_, mut s)) = inc.next().await {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 << 10];
                    loop {
                        match s.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if s.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = s.close().await;
                });
            }
        });
    }

    pub async fn open(&self, peer: PeerId, proto: &str) -> Result<libp2p_stream::Stream, String> {
        let mut c = self.control.clone();
        c.open_stream(
            peer,
            StreamProtocol::try_from_owned(proto.to_string()).unwrap(),
        )
        .await
        .map_err(|e| e.to_string())
    }

    /// Registers with the relay and returns its answer.
    pub async fn register(&self, r: &Relay, req: &RegisterRequest) -> RegisterResponse {
        self.connect(r).await;
        self.register_with(r.peer_id(), req)
            .await
            .expect("an answer")
    }

    /// Registers with a relay already connected to.
    pub async fn register_with(
        &self,
        relay: PeerId,
        req: &RegisterRequest,
    ) -> Result<RegisterResponse, String> {
        let mut s = self.open(relay, PROTO_REGISTER).await?;
        write_message(&mut s, req, MAX_REGISTER)
            .await
            .map_err(|e| e.to_string())?;
        read_message(&mut s, MAX_ANSWER)
            .await
            .map_err(|e| e.to_string())
    }

    /// Dials `server` through the relay at `relay_addr` and opens an echo stream.
    pub async fn open_echo_via(
        &self,
        relay_addr: &Multiaddr,
        server: PeerId,
    ) -> Result<libp2p_stream::Stream, String> {
        let circuit = relay_addr
            .clone()
            .with(Protocol::P2pCircuit)
            .with(Protocol::P2p(server));
        self.dial(circuit, server).await?;
        self.open(server, ECHO).await
    }

    /// Dials `server` through the relay and sends `n` bytes through and back.
    pub async fn through(&self, r: &Relay, server: PeerId, n: usize) -> Result<Duration, String> {
        let circuit = tcp_addr(r)
            .with(Protocol::P2pCircuit)
            .with(Protocol::P2p(server));
        let start = std::time::Instant::now();
        self.dial(circuit, server).await?;
        let s = self.open(server, ECHO).await?;
        let (mut rd, mut wr) = s.split();
        let send = async move {
            let data = vec![b'x'; n];
            wr.write_all(&data).await?;
            wr.close().await
        };
        let recv = async move {
            let mut got = Vec::new();
            rd.read_to_end(&mut got).await.map(|_| got.len())
        };
        let (a, b) =
            tokio::time::timeout(Duration::from_secs(40), futures::future::join(send, recv))
                .await
                .map_err(|_| "timed out".to_string())?;
        a.map_err(|e| e.to_string())?;
        let got = b.map_err(|e| e.to_string())?;
        if got != n {
            return Err(format!("{got} of {n} bytes came back"));
        }
        Ok(start.elapsed())
    }
}

pub fn req(key: &str, devices: &[PeerId]) -> RegisterRequest {
    RegisterRequest {
        v: 1,
        key: key.into(),
        name: String::new(),
        devices: devices.iter().map(|d| d.to_string()).collect(),
        ..RegisterRequest::default()
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The browser's libp2p node: it only ever calls others, over WebRTC, and through a relay to a server behind it.

// What the derive makes of a behaviour that never says anything.
#![allow(unreachable_code)]

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use futures::{
    FutureExt, StreamExt,
    channel::{mpsc, oneshot},
};
use futures_timer::Delay;
use libp2p::{
    Multiaddr, PeerId, Stream, StreamProtocol, Swarm, SwarmBuilder, identify,
    identity::Keypair,
    multiaddr::Protocol,
    noise, ping, relay,
    swarm::{
        ConnectionId, NetworkBehaviour, SwarmEvent,
        dial_opts::{DialOpts, PeerCondition},
    },
    yamux,
};
use libp2p_stream::{Control, OpenStreamError};

use crate::{
    meet::LOOK,
    webrtc::{self, Prepared},
};

/// Counts as a request under way until it is dropped.
pub struct Asking(Rc<Cell<usize>>);

impl Asking {
    pub fn new(node: &Node) -> Asking {
        node.asking.set(node.asking.get() + 1);
        Asking(node.asking.clone())
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[derive(NetworkBehaviour)]
struct Behaviour {
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    stream: libp2p_stream::Behaviour,
    relay: relay::client::Behaviour,
}

/// The open connections of each peer, and the relay each goes through.
pub type Ways = HashMap<PeerId, HashMap<ConnectionId, Option<PeerId>>>;
/// Relays that only introduce: they pass nothing else on.
pub type Introduced = HashSet<PeerId>;

/// A relay that passes on less than this only introduces.
const WHOLE: u64 = 1 << 20;

enum Ask {
    Dial(PeerId, Vec<Multiaddr>, oneshot::Sender<Result<(), String>>),
    /// Closes the relayed ones, or all.
    Close(PeerId, bool),
}

#[derive(Clone)]
pub struct Node {
    control: Control,
    pub prepared: Prepared,
    pub ways: Rc<RefCell<Ways>>,
    introduced: Rc<RefCell<Introduced>>,
    /// Requests under way.
    pub asking: Rc<Cell<usize>>,
    ask: mpsc::UnboundedSender<Ask>,
}

impl Node {
    pub fn start(key: Keypair) -> Result<Node, String> {
        let prepared = Prepared::default();
        let transport = webrtc::Transport::boxed(&key, prepared.clone());
        let streams = libp2p_stream::Behaviour::new();
        let control = streams.new_control();
        let agent = identify::Config::new("/wittymedia/1.0.0".into(), key.public())
            .with_agent_version("wittymedia/1".into());
        let swarm = SwarmBuilder::with_existing_identity(key)
            .with_wasm_bindgen()
            .with_other_transport(|_| transport)
            .unwrap_or_else(|never| match never {})
            .with_relay_client(noise::Config::new, yamux::Config::default)
            .map_err(|e| e.to_string())?
            .with_behaviour(|_, relay| Behaviour {
                identify: identify::Behaviour::new(agent),
                ping: ping::Behaviour::new(
                    ping::Config::new().with_interval(Duration::from_secs(15)),
                ),
                stream: streams,
                relay,
            })
            .unwrap_or_else(|never| match never {})
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(300)))
            .build();
        let (ask, asked) = mpsc::unbounded();
        let ways: Rc<RefCell<Ways>> = Rc::default();
        let introduced: Rc<RefCell<Introduced>> = Rc::default();
        wasm_bindgen_futures::spawn_local(run(swarm, asked, ways.clone(), introduced.clone()));
        Ok(Node {
            control,
            prepared,
            ways,
            introduced,
            asking: Rc::default(),
            ask,
        })
    }

    /// Connects by any of these addresses, also when there is a connection already.
    pub async fn dial(&self, peer: PeerId, addrs: Vec<Multiaddr>) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.ask.unbounded_send(Ask::Dial(peer, addrs, tx));
        rx.await.map_err(|_| "stopped".to_owned())?
    }

    /// Closes the connections to a peer, or those through relays; says which relays those were.
    pub fn close(&self, peer: PeerId, only_relayed: bool) -> HashSet<PeerId> {
        let used = self
            .ways
            .borrow()
            .get(&peer)
            .map(|w| w.values().flatten().copied().collect())
            .unwrap_or_default();
        let _ = self.ask.unbounded_send(Ask::Close(peer, only_relayed));
        used
    }

    /// A new stream. One of two connections may be on its way out: then it is asked again.
    pub async fn open(&self, peer: PeerId, protocol: &'static str) -> Result<Stream, String> {
        let mut control = self.control.clone();
        // A better connection is there: the other one closes any moment, and it can't be said here which one is taken.
        while self
            .ways
            .borrow()
            .get(&peer)
            .is_some_and(|w| w.values().any(Option::is_none) && w.values().any(Option::is_some))
        {
            Delay::new(LOOK).await;
        }
        for wait in [50, 200, 500] {
            match control
                .open_stream(peer, StreamProtocol::new(protocol))
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(e @ OpenStreamError::UnsupportedProtocol(_)) => return Err(e.to_string()),
                Err(_) => Delay::new(Duration::from_millis(wait)).await,
            }
        }
        control
            .open_stream(peer, StreamProtocol::new(protocol))
            .await
            .map_err(|e| e.to_string())
    }

    /// `direct`, `relayed`, `introduced` (a relay that passes nothing else on), or nothing.
    pub fn way(&self, peer: &PeerId) -> Option<&'static str> {
        let ways = self.ways.borrow();
        let of = ways.get(peer).filter(|w| !w.is_empty())?;
        Some(if of.values().any(Option::is_none) {
            "direct"
        } else if of
            .values()
            .flatten()
            .all(|relay| self.introduced.borrow().contains(relay))
        {
            "introduced"
        } else {
            "relayed"
        })
    }
}

async fn run(
    mut swarm: Swarm<Behaviour>,
    mut asked: mpsc::UnboundedReceiver<Ask>,
    ways: Rc<RefCell<Ways>>,
    introduced: Rc<RefCell<Introduced>>,
) {
    let mut dialling: HashMap<ConnectionId, oneshot::Sender<Result<(), String>>> = HashMap::new();
    loop {
        futures::select! {
            ask = asked.next() => match ask {
                // The page let go of it.
                None => return,
                Some(Ask::Dial(peer, addrs, tell)) => {
                    let opts = DialOpts::peer_id(peer).addresses(addrs).condition(PeerCondition::Always).build();
                    let id = opts.connection_id();
                    match swarm.dial(opts) {
                        Ok(()) => { dialling.insert(id, tell); }
                        Err(e) => { let _ = tell.send(Err(e.to_string())); }
                    }
                }
                Some(Ask::Close(peer, only_relayed)) => {
                    let of = ways.borrow().get(&peer).cloned().unwrap_or_default();
                    for (id, relayed) in of {
                        if relayed.is_some() || !only_relayed {
                            swarm.close_connection(id);
                        }
                    }
                }
            },
            event = swarm.next().fuse() => match event {
                None => return,
                Some(SwarmEvent::ConnectionEstablished { peer_id, connection_id, endpoint, .. }) => {
                    ways.borrow_mut().entry(peer_id).or_default().insert(connection_id, relay_of(endpoint.get_remote_address()));
                    if let Some(tell) = dialling.remove(&connection_id) {
                        let _ = tell.send(Ok(()));
                    }
                }
                // Said before the connection to the server itself is there.
                Some(SwarmEvent::Behaviour(BehaviourEvent::Relay(relay::client::Event::OutboundCircuitEstablished {
                    relay_peer_id, limit,
                }))) => {
                    let most = limit.and_then(|l| l.data_in_bytes()).filter(|n| *n > 0);
                    if most.is_some_and(|n| n < WHOLE) {
                        introduced.borrow_mut().insert(relay_peer_id);
                    } else {
                        introduced.borrow_mut().remove(&relay_peer_id);
                    }
                }
                Some(SwarmEvent::ConnectionClosed { peer_id, connection_id, .. }) => {
                    if let Some(of) = ways.borrow_mut().get_mut(&peer_id) {
                        of.remove(&connection_id);
                    }
                }
                Some(SwarmEvent::OutgoingConnectionError { connection_id, error, .. }) => {
                    if let Some(tell) = dialling.remove(&connection_id) {
                        let _ = tell.send(Err(error.to_string()));
                    }
                }
                _ => {}
            },
        }
    }
}

/// The relay an address goes through.
pub fn relay_of(addr: &Multiaddr) -> Option<PeerId> {
    let mut last = None;
    for part in addr {
        match part {
            Protocol::P2p(id) => last = Some(id),
            Protocol::P2pCircuit => return last,
            _ => {}
        }
    }
    None
}

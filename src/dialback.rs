// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Tells a server whether it can be reached from outside, by calling it back (AutoNAT v2).
//!
//! The libp2p server for this calls whatever address it is asked to. This one calls only the address the one who asks is
//! connected from, whatever the port, so that nobody can have another computer called, or look around in this one's
//! network.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::task::{Context, Poll};

use libp2p::PeerId;
use libp2p::core::transport::PortUse;
use libp2p::core::{Endpoint, Multiaddr};
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm,
};
use libp2p_autonat::v2::server;

use crate::registry::ip_of;

/// Called for an address that isn't the asker's own.
#[derive(Debug, thiserror::Error)]
#[error("only the address the asker is connected from is called back")]
struct NotTheirs;

#[derive(Default)]
pub struct Behaviour {
    inner: server::Behaviour,
    /// Where each connection from outside comes from.
    from: HashMap<ConnectionId, (PeerId, IpAddr)>,
    /// The calls under way that were asked for here. Every other connection this program makes is none of this one's
    /// business.
    calls: HashSet<ConnectionId>,
}

impl Behaviour {
    fn theirs(&self, peer: Option<PeerId>, addresses: &[Multiaddr]) -> bool {
        !addresses.is_empty()
            && addresses.iter().all(|address| {
                ip_of(address).is_some_and(|ip| {
                    self.from
                        .values()
                        .any(|(who, at)| Some(*who) == peer && *at == ip)
                })
            })
    }
}

impl NetworkBehaviour for Behaviour {
    type ConnectionHandler = THandler<server::Behaviour>;
    type ToSwarm = server::Event;

    fn handle_pending_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: Option<PeerId>,
        addresses: &[Multiaddr],
        _role: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        if self.calls.contains(&id) && !self.theirs(peer, addresses) {
            return Err(ConnectionDenied::new(NotTheirs));
        }
        Ok(Vec::new())
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        if let Some(ip) = ip_of(remote) {
            self.from.insert(id, (peer, ip));
        }
        self.inner
            .handle_established_inbound_connection(id, peer, local, remote)
    }

    fn handle_established_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        address: &Multiaddr,
        role: Endpoint,
        port: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.inner
            .handle_established_outbound_connection(id, peer, address, role, port)
    }

    fn on_swarm_event(&mut self, event: FromSwarm) {
        match &event {
            FromSwarm::ConnectionClosed(closed) => {
                self.from.remove(&closed.connection_id);
                self.calls.remove(&closed.connection_id);
            }
            FromSwarm::DialFailure(failed) => {
                self.calls.remove(&failed.connection_id);
            }
            FromSwarm::ListenFailure(failed) => {
                self.from.remove(&failed.connection_id);
            }
            _ => {}
        }
        self.inner.on_swarm_event(event);
    }

    fn on_connection_handler_event(
        &mut self,
        peer: PeerId,
        id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        self.inner.on_connection_handler_event(peer, id, event);
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        let next = self.inner.poll(cx);
        if let Poll::Ready(ToSwarm::Dial { opts }) = &next {
            self.calls.insert(opts.connection_id());
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_askers_own_address_is_called() {
        let (asker, other) = (PeerId::random(), PeerId::random());
        let mut me = Behaviour::default();
        me.from.insert(
            ConnectionId::new_unchecked(1),
            (asker, "203.0.113.7".parse().unwrap()),
        );
        me.from.insert(
            ConnectionId::new_unchecked(2),
            (other, "198.51.100.2".parse().unwrap()),
        );
        let call = ConnectionId::new_unchecked(3);
        me.calls.insert(call);
        let mut ask = |id, peer, address: &str| {
            me.handle_pending_outbound_connection(
                id,
                Some(peer),
                &[address.parse().unwrap()],
                Endpoint::Dialer,
            )
            .is_ok()
        };
        assert!(
            ask(call, asker, "/ip4/203.0.113.7/tcp/4001"),
            "their own address, on another port"
        );
        assert!(ask(call, asker, "/ip4/203.0.113.7/udp/4001/quic-v1"));
        for not_theirs in [
            "/ip4/192.168.1.1/tcp/80",
            "/ip4/127.0.0.1/tcp/22",
            "/ip4/198.51.100.2/tcp/4001",
            "/dns4/example.org/tcp/443",
        ] {
            assert!(!ask(call, asker, not_theirs), "{not_theirs}");
        }
        assert!(
            ask(
                ConnectionId::new_unchecked(9),
                asker,
                "/ip4/192.168.1.1/tcp/80"
            ),
            "somebody else's call"
        );
    }
}

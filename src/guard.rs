// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the relay may hold, whatever anyone sends it: connections for every
//! server and circuit the configuration allows and no more; at most one
//! address's share at a time (an IPv4 address, or an IPv6 /56 and /48); a pace
//! for new ones from one address; and a smaller share for connections that
//! haven't finished saying who they are. Counts are kept as numbers per
//! network: addresses never leave this file's table.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use libp2p::PeerId;
use libp2p::core::transport::PortUse;
use libp2p::core::{Endpoint, Multiaddr};
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm, dummy,
};

use crate::config::Config;
use crate::health::{ConnUse, PerNet};
use crate::registry::{NO_IP, conn_net_of, ip_of};

#[derive(Clone, Copy)]
struct ConnInfo {
    ip: IpAddr,
    inbound: bool,
    seq: u64,
}

struct Rate {
    tokens: f64,
    at: Instant,
}

#[derive(Default)]
struct Inner {
    conns: HashMap<ConnectionId, (PeerId, ConnInfo)>,
    pending: HashSet<ConnectionId>,
    by_net: HashMap<IpAddr, i64>,
    by_net48: HashMap<IpAddr, i64>,
    rate: HashMap<IpAddr, Rate>,
}

/// The relay's connections, counted.
pub struct ConnTable {
    inner: Mutex<Inner>,
    budget: AtomicI64,
    transient: AtomicI64,
    per_address: AtomicI64,
    memory_max: AtomicI64,
    seq: std::sync::atomic::AtomicU64,
}

fn net48(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(a) => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(a) & (u128::MAX << 80))),
    }
}

/// What this process uses, in MiB, when the system says.
pub fn process_mib() -> f64 {
    memory_stats::memory_stats().map_or(0.0, |s| s.physical_mem as f64 / (1 << 20) as f64)
}

impl ConnTable {
    pub fn new(cfg: &Config) -> Arc<ConnTable> {
        let t = ConnTable {
            inner: Mutex::new(Inner::default()),
            budget: 0.into(),
            transient: 0.into(),
            per_address: 0.into(),
            memory_max: 0.into(),
            seq: 0.into(),
        };
        t.apply(cfg);
        Arc::new(t)
    }

    /// Takes the connection limits of `cfg` for every connection from now on;
    /// those open stay open.
    pub fn apply(&self, cfg: &Config) {
        let budget = cfg.conn_budget();
        self.budget.store(budget, Relaxed);
        self.transient
            .store(std::cmp::max(64, budget / 4), Relaxed);
        self.per_address.store(cfg.per_address(), Relaxed);
        self.memory_max.store(cfg.limits.memory_mib, Relaxed);
    }

    /// Whether a new inbound connection from `ip` may start.
    fn admit(&self, ip: IpAddr, now: Instant) -> Result<(), &'static str> {
        let mut g = self.inner.lock().unwrap();
        if g.conns.len() as i64 + g.pending.len() as i64 >= self.budget.load(Relaxed) {
            return Err("the relay holds as many connections as it takes");
        }
        if g.pending.len() as i64 >= self.transient.load(Relaxed) {
            return Err("too many connections haven't said who they are yet");
        }
        let n = self.per_address.load(Relaxed);
        let net = conn_net_of(ip);
        if g.by_net.get(&net).copied().unwrap_or(0) >= n
            || g.by_net48.get(&net48(ip)).copied().unwrap_or(0) >= 4 * n
        {
            return Err("this address holds as many connections as it may");
        }
        if !ip.is_loopback() {
            // A burst of n, then two a second.
            if g.rate.len() > 4096 {
                g.rate
                    .retain(|_, r| now.duration_since(r.at) < Duration::from_secs(60));
            }
            let r = g.rate.entry(net).or_insert(Rate {
                tokens: n as f64,
                at: now,
            });
            r.tokens = (r.tokens
                + now.duration_since(r.at).as_secs_f64() * crate::health::NEW_CONN_PER_SEC as f64)
                .min(n as f64);
            r.at = now;
            if r.tokens < 1.0 {
                return Err("this address is making connections too fast");
            }
            r.tokens -= 1.0;
        }
        drop(g);
        let memory_max = self.memory_max.load(Relaxed);
        if memory_max > 0 {
            let used = process_mib();
            if used > memory_max as f64 {
                return Err("the relay is at its memory limit");
            }
        }
        Ok(())
    }

    fn established(&self, id: ConnectionId, peer: PeerId, mut info: ConnInfo) {
        let mut g = self.inner.lock().unwrap();
        info.seq = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.pending.remove(&id);
        *g.by_net.entry(conn_net_of(info.ip)).or_insert(0) += 1;
        *g.by_net48.entry(net48(info.ip)).or_insert(0) += 1;
        g.conns.insert(id, (peer, info));
    }

    fn closed(&self, id: ConnectionId) {
        let mut g = self.inner.lock().unwrap();
        g.pending.remove(&id);
        if let Some((_, info)) = g.conns.remove(&id) {
            for (map, key) in [(0, conn_net_of(info.ip)), (1, net48(info.ip))] {
                let m = if map == 0 {
                    &mut g.by_net
                } else {
                    &mut g.by_net48
                };
                if let Some(c) = m.get_mut(&key) {
                    *c -= 1;
                    if *c <= 0 {
                        m.remove(&key);
                    }
                }
            }
        }
    }

    /// Where the newest inbound connection of `peer` came from.
    pub fn ip_of_peer(&self, peer: &PeerId) -> Option<IpAddr> {
        let g = self.inner.lock().unwrap();
        g.conns
            .iter()
            .filter(|(_, (p, i))| p == peer && i.inbound)
            .max_by_key(|(_, (_, i))| i.seq)
            .map(|(_, (_, i))| i.ip)
    }

    /// How many connections there are now, and how many each address holds.
    pub fn use_now(&self) -> (ConnUse, PerNet) {
        let g = self.inner.lock().unwrap();
        let mut u = ConnUse {
            budget: self.budget.load(Relaxed),
            unidentified_max: self.transient.load(Relaxed),
            unidentified: g.pending.len() as i64,
            memory_max: self.memory_max.load(Relaxed),
            memory_mib: process_mib(),
            ..Default::default()
        };
        for (_, (_, i)) in g.conns.iter() {
            u.open += 1;
            if i.inbound {
                u.inbound += 1;
            } else {
                u.outbound += 1;
            }
        }
        (u, g.by_net.clone())
    }

    pub fn open(&self) -> i64 {
        self.inner.lock().unwrap().conns.len() as i64
    }
}

/// The limits, as a behaviour.
pub struct Guard {
    table: Arc<ConnTable>,
}

impl Guard {
    pub fn new(table: Arc<ConnTable>) -> Guard {
        Guard { table }
    }
}

impl NetworkBehaviour for Guard {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_pending_inbound_connection(
        &mut self,
        id: ConnectionId,
        _local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        let ip = ip_of(remote).unwrap_or(NO_IP);
        self.table
            .admit(ip, Instant::now())
            .map_err(ConnectionDenied::new)?;
        self.table.inner.lock().unwrap().pending.insert(id);
        Ok(())
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        _local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.table.established(
            id,
            peer,
            ConnInfo {
                ip: ip_of(remote).unwrap_or(NO_IP),
                inbound: true,
                seq: 0,
            },
        );
        Ok(dummy::ConnectionHandler)
    }

    fn handle_established_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        addr: &Multiaddr,
        _role: Endpoint,
        _port_use: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.table.established(
            id,
            peer,
            ConnInfo {
                ip: ip_of(addr).unwrap_or(NO_IP),
                inbound: false,
                seq: 0,
            },
        );
        Ok(dummy::ConnectionHandler)
    }

    fn on_swarm_event(&mut self, event: FromSwarm) {
        match event {
            FromSwarm::ConnectionClosed(c) => self.table.closed(c.connection_id),
            FromSwarm::ListenFailure(f) => {
                self.table
                    .inner
                    .lock()
                    .unwrap()
                    .pending
                    .remove(&f.connection_id);
            }
            _ => {}
        }
    }

    fn on_connection_handler_event(
        &mut self,
        _: PeerId,
        _: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        libp2p::core::util::unreachable(event)
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REL-020: the memory limit refuses new connections once the relay's own memory is past it.
    /// (Go capped its collector; Rust has none, so the limit is held at the door instead.)
    #[test]
    fn a_relay_past_its_memory_limit_takes_no_new_connections() {
        let t = ConnTable::new(&Config::default());
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let now = Instant::now();
        if process_mib() < 1.0 {
            return; // this system will not say how much memory the relay uses
        }
        assert_eq!(t.admit(ip, now), Ok(()), "well inside the default limit");
        t.memory_max.store(1, Relaxed);
        assert_eq!(t.admit(ip, now), Err("the relay is at its memory limit"));
        t.memory_max.store(0, Relaxed);
        assert_eq!(t.admit(ip, now), Ok(()), "0 is no limit");
        // The page and the metrics say how much it uses and what the limit is.
        let (u, _) = t.use_now();
        assert!(u.memory_mib >= 1.0 && u.memory_max == 0);
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Finds the best way to a server: every address at once, then a straight one when only a relay answered.

use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use futures::future::{Either, FutureExt, select, select_ok};
use futures_timer::Delay;
use libp2p::{Multiaddr, PeerId, multiaddr::Protocol};

use crate::{
    node::{Node, relay_of},
    webrtc::prepare,
    words::{Meet, PROTO_MEET, Where, talk},
};

/// How long a straight address known beforehand gets before a relay is used meanwhile.
const HEAD_START: Duration = Duration::from_millis(400);
/// How long requests under way have before the relayed connection is closed for the straight one.
const LEAVE_AFTER: Duration = Duration::from_secs(2);
/// How often it is looked whether they are done.
pub const LOOK: Duration = Duration::from_millis(20);
const MEET: Duration = Duration::from_secs(15);

fn socket(addr: &Multiaddr) -> Option<SocketAddr> {
    let mut parts = addr.iter();
    let ip = match parts.next()? {
        Protocol::Ip4(ip) => ip.into(),
        Protocol::Ip6(ip) => ip.into(),
        _ => return None,
    };
    match parts.next()? {
        Protocol::Udp(port) => Some(SocketAddr::new(ip, port)),
        _ => None,
    }
}

/// An address of the internet, not of a network at home.
fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            let shared = a == 100 && (64..128).contains(&b);
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || shared
                || a == 0
                || a >= 224)
        }
        IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000,
    }
}

fn for_browsers(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| p == Protocol::WebRTCDirect)
}

/// The addresses a browser can use, each ending in the server's ID.
pub fn usable(server: PeerId, addrs: &[String]) -> Vec<Multiaddr> {
    let mut out: Vec<Multiaddr> = Vec::new();
    for text in addrs {
        let Ok(mut addr) = text.parse::<Multiaddr>() else {
            continue;
        };
        if addr.iter().last() != Some(Protocol::P2p(server)) {
            if matches!(addr.iter().last(), Some(Protocol::P2p(_))) {
                continue;
            }
            addr.push(Protocol::P2p(server));
        }
        // Never this computer, and never where a service is.
        let fits = socket(&addr).is_some_and(|a| {
            (cfg!(feature = "here") || !a.ip().is_loopback())
                && !a.ip().is_unspecified()
                && (a.port() >= 1024 || relay_of(&addr).is_some())
        });
        if for_browsers(&addr) && fits && !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

/// The addresses of each relay itself, and one of the server's through it.
fn relays(circuits: &[Multiaddr]) -> Vec<(PeerId, Vec<Multiaddr>, Multiaddr)> {
    let mut out: Vec<(PeerId, Vec<Multiaddr>, Multiaddr)> = Vec::new();
    for circuit in circuits {
        let Some(relay) = relay_of(circuit) else {
            continue;
        };
        let own = circuit
            .iter()
            .take_while(|p| *p != Protocol::P2pCircuit)
            .collect();
        match out.iter_mut().find(|(id, ..)| *id == relay) {
            Some((_, all, _)) => all.push(own),
            None => out.push((relay, vec![own], circuit.clone())),
        }
    }
    out
}

/// Through whichever relay answers first. The relay is called at all its addresses before the server is asked for:
/// libp2p tries only the first address of a relay by itself, and that may be IPv6 on a network without it.
async fn through(node: &Node, server: PeerId, circuits: &[Multiaddr]) -> Result<(), String> {
    let tries = relays(circuits).into_iter().map(|(relay, own, circuit)| {
        async move {
            if node.way(&relay).is_none() {
                node.dial(relay, own).await?;
            }
            node.dial(server, vec![circuit]).await
        }
        .boxed_local()
    });
    select_ok(tries).await.map(|_| ())
}

/// Connects. Says how: `direct`, `relayed`, or `introduced` while only a relay that passes nothing on is there.
pub async fn connect(
    node: &Node,
    server: PeerId,
    addrs: Vec<Multiaddr>,
) -> Result<&'static str, String> {
    let (relayed, straight): (Vec<_>, Vec<_>) =
        addrs.into_iter().partition(|a| relay_of(a).is_some());
    if relayed.is_empty() && straight.is_empty() {
        return Err("no address a browser can use".into());
    }
    let near = Box::pin(async {
        if straight.is_empty() {
            Err("no straight address".to_owned())
        } else {
            node.dial(server, straight.clone()).await
        }
    });
    let around = Box::pin(async {
        if relayed.is_empty() {
            return Err("nothing answered at the server's address".to_owned());
        }
        if !straight.is_empty() {
            Delay::new(HEAD_START).await;
        }
        through(node, server, &relayed).await
    });
    match select(near, around).await {
        Either::Left((Ok(()), _)) | Either::Right((Ok(()), _)) => {}
        Either::Left((Err(_), other)) => other.await?,
        Either::Right((Err(e), other)) => other.await.map_err(|_| e)?,
    }
    Ok(node.way(&server).unwrap_or("relayed"))
}

/// From a relayed connection to a straight one: both ends say where they are seen from and send at the same time.
pub async fn meet(node: &Node, server: PeerId, relays: &[Multiaddr]) -> Result<(), String> {
    // Every address of theirs: one of them may be of a kind this network hasn't got.
    let mut ask: Vec<SocketAddr> = Vec::new();
    for at in relays.iter().filter(|a| relay_of(a).is_some()) {
        ask.extend(socket(at).filter(|at| !ask.contains(at) && ask.len() < 4));
    }
    let go = Box::pin(async {
        let ready = prepare(&ask).await.map_err(|e| e.0)?;
        let mut stream = node.open(server, PROTO_MEET).await?;
        let seen = ready.seen.iter().map(ToString::to_string).collect();
        let at: Where = talk(&mut stream, Some(&Meet { v: 1, seen }))
            .await
            .map_err(|e| e.to_string())?;
        let mut addrs = usable(server, &at.addrs);
        addrs.retain(|a| relay_of(a).is_none());
        // Both are behind the same router: the server's own address at home is worth a try. It never is otherwise, so
        // that no server learns what else is in the network this browser is in.
        let ours =
            |a: &Multiaddr| socket(a).is_some_and(|a| ready.seen.iter().any(|s| s.ip() == a.ip()));
        let together = ready.seen.is_empty() || addrs.iter().any(ours);
        addrs.retain(|a| together || socket(a).is_some_and(|a| public(a.ip())));
        addrs.truncate(4);
        let to: Vec<SocketAddr> = addrs.iter().filter_map(socket).collect();
        let Some(first) = addrs.into_iter().next() else {
            return Err("the server doesn't know where it is seen from".to_owned());
        };
        node.prepared.put(to, ready);
        node.dial(server, vec![first]).await
    });
    match select(go, Delay::new(MEET)).await {
        Either::Left((done, _)) => done?,
        Either::Right(_) => return Err("no straight way".into()),
    }
    // New requests wait until the old connection is gone, so that none begins on it.
    let mut waited = Duration::ZERO;
    while node.asking.get() > 0 && waited < LEAVE_AFTER {
        Delay::new(LOOK).await;
        waited += LOOK;
    }
    // Nothing more is asked of the relays either.
    for relay in node.close(server, true) {
        node.close(relay, false);
    }
    Ok(())
}

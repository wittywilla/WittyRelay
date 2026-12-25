// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Puts made-up servers and devices on a relay you run, so its admin page has
//! something to show: for screenshots and for trying a relay out. Each made-up
//! server registers and holds a place; each of its devices connects through the
//! relay and streams bytes there and back. Point it only at your own relay.
//!
//! ```text
//! cargo run --example fakeload -- --relay /ip4/127.0.0.1/tcp/4001/p2p/12D3KooW... --key KEY --servers 4 --devices 2
//! ```
//!
//! The relay needs WITTYRELAY_ALLOW_PRIVATE=1 (everything here comes from one
//! private address) and a WITTYRELAY_PER_IP of at least --servers. Keep
//! servers x (devices + 1) under the relay's per-address connection limit.

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::Duration;

use common::{Node, req};
use futures::{AsyncReadExt, AsyncWriteExt};
use libp2p::multiaddr::Protocol;
use libp2p::{Multiaddr, PeerId};
use wittyrelay::protocol::RegisterRequest;

struct Args {
    relay: String,
    key: String,
    servers: usize,
    devices: usize,
    kbps: u64,
    refusals: bool,
}

fn args() -> Args {
    let mut a = Args {
        relay: String::new(),
        key: String::new(),
        servers: 4,
        devices: 2,
        kbps: 2000,
        refusals: true,
    };
    let mut it = std::env::args().skip(1);
    while let Some(f) = it.next() {
        let f = f.trim_start_matches('-').to_string();
        let mut v = || {
            it.next()
                .unwrap_or_else(|| usage(&format!("--{f} needs a value")))
        };
        match f.as_str() {
            "relay" => a.relay = v(),
            "key" => a.key = v(),
            "servers" => {
                a.servers = v()
                    .parse()
                    .unwrap_or_else(|_| usage("--servers is a number"))
            }
            "devices" => {
                a.devices = v()
                    .parse()
                    .unwrap_or_else(|_| usage("--devices is a number"))
            }
            "kbps" => a.kbps = v().parse().unwrap_or_else(|_| usage("--kbps is a number")),
            "refusals" => a.refusals = v() != "false",
            _ => usage(&format!("unknown flag --{f}")),
        }
    }
    a
}

fn usage(msg: &str) -> ! {
    eprintln!(
        "{msg}\nfakeload --relay <address ending in /p2p/ID> [--key KEY] [--servers 4] [--devices 2] [--kbps 2000] [--refusals true]"
    );
    std::process::exit(2)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let a = args();
    let addr: Multiaddr = a
        .relay
        .parse()
        .unwrap_or_else(|_| usage("--relay is not a multiaddr"));
    let Some(Protocol::P2p(relay_id)) = addr.iter().last() else {
        usage("--relay must end in /p2p/<its ID>")
    };
    let mut seed = 10u8;
    let mut next = || {
        seed = seed.wrapping_add(1);
        seed
    };
    let mut keep: Vec<Node> = vec![];
    for i in 0..a.servers {
        let srv = common::node(next());
        let devs: Vec<Node> = (0..a.devices).map(|_| common::node(next())).collect();
        let ids: Vec<PeerId> = devs.iter().map(|d| d.id).collect();
        if let Err(e) = srv.dial(addr.clone(), relay_id).await {
            eprintln!("server {}: {e}", i + 1);
            continue;
        }
        let mut rq = req(&a.key, &ids);
        rq.name = format!("fake server {}", i + 1);
        match srv.register_with(relay_id, &rq).await {
            Ok(r) if r.ok => {}
            Ok(r) => {
                eprintln!("server {}: {}", i + 1, r.error);
                continue;
            }
            Err(e) => {
                eprintln!("server {}: {e}", i + 1);
                continue;
            }
        }
        srv.serve_echo();
        if let Err(e) = srv.reserve_at(addr.clone()).await {
            eprintln!("server {} holding a place: {e}", i + 1);
            continue;
        }
        eprintln!("server {}: registered with {} devices", i + 1, devs.len());
        tokio::spawn(renew(srv.control.clone(), relay_id, a.key.clone(), ids));
        for d in devs {
            let (addr, sid, kbps) = (addr.clone(), srv.id, a.kbps);
            tokio::spawn(async move {
                device(&d, &addr, sid, kbps).await;
            });
        }
        keep.push(srv);
    }
    if a.refusals {
        let h = common::node(next());
        let _ = h.dial(addr.clone(), relay_id).await;
        let _ = h
            .register_with(
                relay_id,
                &RegisterRequest {
                    proof: String::new(),
                    v: 1,
                    key: "not-a-key-this-relay-knows".into(),
                    name: "wrong key".into(),
                    devices: vec![],
                    invites: vec![],
                },
            )
            .await;
        let stranger = common::node(next());
        let ghost = common::node(next()).id;
        let addr2 = addr.clone();
        tokio::spawn(async move {
            let _ = stranger.dial(addr2.clone(), relay_id).await;
            let _ = stranger.open_echo_via(&addr2, ghost).await;
        });
    }
    let _ = tokio::signal::ctrl_c().await;
    drop(keep);
}

/// A server renews its registration every five minutes.
async fn renew(mut c: libp2p_stream::Control, relay: PeerId, key: String, devices: Vec<PeerId>) {
    loop {
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        let Ok(mut s) = c
            .open_stream(
                relay,
                libp2p::swarm::StreamProtocol::new(wittyrelay::protocol::PROTO_REGISTER),
            )
            .await
        else {
            continue;
        };
        let mut rq = req(&key, &devices);
        rq.name = "fake server".into();
        let _ =
            wittyrelay::protocol::write_message(&mut s, &rq, wittyrelay::protocol::MAX_REGISTER)
                .await;
        let _: Result<wittyrelay::protocol::RegisterResponse, _> =
            wittyrelay::protocol::read_message(&mut s, wittyrelay::protocol::MAX_ANSWER).await;
    }
}

/// A device connects to its server through the relay and streams there and
/// back, reconnecting when the relay ends the connection.
async fn device(d: &Node, relay_addr: &Multiaddr, server: PeerId, kbps: u64) {
    if d.dial(
        relay_addr.clone(),
        relay_addr
            .iter()
            .find_map(|p| {
                if let Protocol::P2p(i) = p {
                    Some(i)
                } else {
                    None
                }
            })
            .unwrap(),
    )
    .await
    .is_err()
    {
        return;
    }
    let buf = vec![0u8; 8 << 10];
    let every = Duration::from_secs_f64(buf.len() as f64 * 8.0 / (kbps.max(1) as f64 * 1000.0));
    loop {
        let Ok(s) = d.open_echo_via(relay_addr, server).await else {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        let (mut rd, mut wr) = s.split();
        let drain = tokio::spawn(async move {
            let mut sink = vec![0u8; 8 << 10];
            while matches!(rd.read(&mut sink).await, Ok(n) if n > 0) {}
        });
        while wr.write_all(&buf).await.is_ok() {
            tokio::time::sleep(every).await;
        }
        drain.abort();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

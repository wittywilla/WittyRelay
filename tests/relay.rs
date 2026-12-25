// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay on 127.0.0.1 with plain libp2p nodes: registration, places,
//! circuits, speed, health, the snapshot and the HTTP port.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use futures::{AsyncReadExt, AsyncWriteExt};
use wittyrelay::config::{Config, Tap};
use wittyrelay::http;
use wittyrelay::httpd::{self, Req};
use wittyrelay::protocol::*;

#[tokio::test]
async fn only_registered_servers_and_their_devices() {
    let r = start_relay(test_config()).await;
    let (srv, dev, stranger) = (node(2), node(3), node(4));
    srv.serve_echo();
    assert!(
        srv.reserve(&r).await.is_err(),
        "a server that never registered was given a place"
    );
    let res = srv
        .register(&r, &req("wrong-key-0000000000000", &[dev.id]))
        .await;
    assert!(!res.ok && res.reason == "key", "wrong key: {res:?}");
    let res = srv.register(&r, &req("", &[dev.id])).await;
    assert!(!res.ok && res.reason == "key", "no key: {res:?}");
    let mut rq = req(TEST_KEY, &[dev.id]);
    rq.name = "Home".into();
    rq.devices.push("not-an-id".into());
    let res = srv.register(&r, &rq).await;
    assert!(
        res.ok
            && res.ttl_sec == 900
            && res.offer.kbps == 8000
            && res.offer.max_height == 1080
            && res.offer.access == "key",
        "register: {res:?}"
    );
    srv.reserve(&r)
        .await
        .expect("a registered server got no place");
    dev.through(&r, srv.id, 64 << 10)
        .await
        .expect("a listed device couldn't get through");
    assert!(
        stranger.through(&r, srv.id, 1024).await.is_err(),
        "a device the server didn't list got through"
    );
}

#[tokio::test]
async fn open_access_still_needs_registration() {
    let mut cfg = test_config();
    cfg.access = "open".into();
    cfg.keys = vec![];
    let r = start_relay(cfg).await;
    let (srv, dev) = (node(2), node(3));
    srv.serve_echo();
    assert!(
        srv.reserve(&r).await.is_err(),
        "an open relay gave a place without a registration"
    );
    let res = srv.register(&r, &req("", &[dev.id])).await;
    assert!(res.ok && res.offer.access == "open", "{res:?}");
    srv.reserve(&r).await.unwrap();
    dev.through(&r, srv.id, 1024).await.unwrap();
}

#[tokio::test]
async fn speed_is_limited_per_connection() {
    let mut cfg = test_config();
    cfg.limits.kbps = 800; // 100 kB/s each way
    let r = start_relay(cfg).await;
    let (srv, dev) = (node(2), node(3));
    srv.serve_echo();
    srv.register(&r, &req(TEST_KEY, &[dev.id])).await;
    srv.reserve(&r).await.unwrap();
    // 300 kB there and back at 100 kB/s: over two seconds (a quarter second's worth may go at once).
    let d = dev.through(&r, srv.id, 300 << 10).await.unwrap();
    assert!(
        d >= Duration::from_secs(2),
        "300 kB through a relay limited to 100 kB/s took {d:?}"
    );
}

#[tokio::test]
async fn registrations_are_limited() {
    let mut cfg = test_config();
    cfg.limits.servers = 1;
    cfg.limits.register_per_minute = 3;
    let r = start_relay(cfg).await;
    let (a, b) = (node(2), node(3));
    let res = a.register(&r, &req(TEST_KEY, &[])).await;
    assert!(res.ok, "{res:?}");
    let res = b.register(&r, &req(TEST_KEY, &[])).await;
    assert!(
        !res.ok && res.reason == "full",
        "a second server on a relay for one: {res:?}"
    );
    let res = a.register(&r, &req(TEST_KEY, &[])).await;
    assert!(res.ok, "renewal: {res:?}");
    // All from 127.0.0.1: the address has used its three tries.
    let res = a.register(&r, &req(TEST_KEY, &[])).await;
    assert!(
        !res.ok && res.reason == "busy",
        "fourth try in a minute: {res:?}"
    );
    // Too many devices listed.
    let mut cfg2 = test_config();
    cfg2.limits.devices_per_server = 1;
    let r2 = start_relay(cfg2).await;
    let c = node(5);
    let res = c.register(&r2, &req(TEST_KEY, &[a.id, b.id])).await;
    assert!(!res.ok && res.reason == "bad", "{res:?}");
}

#[tokio::test]
async fn relay_info_and_the_http_port() {
    let mut cfg = test_config();
    cfg.name = "Friends' relay".into();
    cfg.note = "Run by Sam".into();
    cfg.metrics_token = "tok".into();
    let r = start_relay(cfg).await;
    let h = node(2);
    h.connect(&r).await;
    let mut s = h.open(r.peer_id(), PROTO_INFO).await.unwrap();
    let o: Offer = read_message(&mut s, MAX_ANSWER).await.unwrap();
    assert!(
        o.name == "Friends' relay"
            && o.note == "Run by Sam"
            && o.kbps == 8000
            && o.software.starts_with("WittyRelay "),
        "{o:?}"
    );

    // Over a real socket.
    let l = httpd::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let stop = Arc::new(tokio::sync::Notify::new());
    tokio::spawn(httpd::serve(
        l,
        http::handler(r.core.clone()),
        8 << 10,
        stop.clone(),
    ));
    for (path, want) in [
        ("/healthz", 200),
        ("/readyz", 200),
        ("/metrics", 401),
        ("/info", 200),
        ("/nothing", 404),
    ] {
        let (code, _) = get(port, path, None).await;
        assert_eq!(code, want, "{path}");
    }
    let (code, body) = get(port, "/metrics", Some("Bearer tok")).await;
    assert!(
        code == 200 && body.contains("wittyrelay_servers 0"),
        "metrics: {body}"
    );
    let (_, body) = get(port, "/info", None).await;
    let v: serde_json::Value =
        serde_json::from_str(body.rsplit("\r\n\r\n").next().unwrap_or("")).unwrap();
    assert_eq!(v["offer"]["health"]["state"], "ok");
    stop.notify_waiters();
}

async fn get(port: u16, path: &str, auth: Option<&str>) -> (u16, String) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let a = auth
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: x\r\n{a}Connection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let code = out.split(' ').nth(1).unwrap().parse().unwrap();
    (code, out)
}

#[tokio::test]
async fn http_routes_follow_the_spec() {
    let mut cfg = test_config();
    cfg.metrics_token = "tok".into();
    let r = start_relay(cfg).await;
    let c = &r.core;
    assert_eq!(
        http::route(c, &Req::new("GET", "/healthz")).text_body(),
        "ok\n"
    );
    assert_eq!(
        http::route(c, &Req::new("GET", "/readyz")).text_body(),
        "ready\n"
    );
    assert_eq!(http::route(c, &Req::new("POST", "/healthz")).status, 405);
    let m = http::route(c, &Req::new("GET", "/metrics"));
    assert!(m.status == 401 && m.header("www-authenticate") == "Bearer");
    let mut rq = Req::new("GET", "/metrics");
    rq.headers
        .push(("authorization".into(), "Bearer tok".into()));
    let m = http::route(c, &rq);
    assert!(
        m.status == 200 && m.header("content-type") == "text/plain; version=0.0.4; charset=utf-8"
    );
    for want in [
        "wittyrelay_load_percent 0",
        "wittyrelay_connections ",
        "wittyrelay_bandwidth_bits ",
    ] {
        assert!(
            m.text_body().contains(want),
            "metrics lack {want:?}: {}",
            m.text_body()
        );
    }
    let i = http::route(c, &Req::new("GET", "/info"));
    assert!(
        i.header("cache-control") == "no-store" && i.header("content-type") == "application/json"
    );
}

/// The relay passes on bytes it can't read: a server's answer crosses it as ciphertext.
#[tokio::test]
async fn the_relay_sees_only_ciphertext() {
    const MARKER: &str = "plaintext-marker-a41c77e0";
    let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
    let s2 = seen.clone();
    let mut cfg = test_config();
    cfg.tap = Tap(Some(Arc::new(move |b: &[u8]| {
        s2.lock().unwrap().extend_from_slice(b)
    })));
    let r = start_relay(cfg).await;
    let (server, dev) = (node(2), node(3));
    server.serve_echo();
    assert!(server.register(&r, &req(TEST_KEY, &[dev.id])).await.ok);
    server.reserve(&r).await.unwrap();
    let msg = MARKER.repeat(1000);
    let circuit = tcp_addr(&r)
        .with(libp2p::multiaddr::Protocol::P2pCircuit)
        .with(libp2p::multiaddr::Protocol::P2p(server.id));
    dev.dial(circuit, server.id).await.unwrap();
    let s = dev.open(server.id, ECHO).await.unwrap();
    let (mut rd, mut wr) = s.split();
    let m2 = msg.clone();
    let (a, b) = futures::future::join(
        async move {
            wr.write_all(m2.as_bytes()).await?;
            wr.close().await
        },
        async move {
            let mut got = Vec::new();
            rd.read_to_end(&mut got).await.map(|_| got)
        },
    )
    .await;
    a.unwrap();
    assert_eq!(b.unwrap(), msg.as_bytes(), "the echo came back wrong");
    let seen = seen.lock().unwrap();
    assert!(
        seen.len() >= 2 * msg.len(),
        "the relay passed on {} bytes; the message there and back is {}",
        seen.len(),
        2 * msg.len()
    );
    assert!(
        !seen.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()),
        "the relay could read what it passed on"
    );
}

/// A registration that is opened and then trickled, or never sent, is cut off.
#[tokio::test]
async fn a_slow_registration_is_cut_off() {
    let mut cfg = test_config();
    cfg.register_wait = Some(Duration::from_millis(400));
    let r = start_relay(cfg).await;
    let h = node(2);
    h.connect(&r).await;
    for trickle in [false, true] {
        let mut s = h.open(r.peer_id(), PROTO_REGISTER).await.unwrap();
        if trickle {
            s.write_all(&[0, 0, 1, 0]).await.unwrap();
        }
        let start = std::time::Instant::now();
        let mut sink = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(15), async {
            if trickle {
                let mut buf = [0u8; 64];
                loop {
                    let _ = s.write_all(b" ").await;
                    tokio::select! {
                        n = s.read(&mut buf) => { match n { Ok(0) | Err(_) => break, Ok(n) => sink.extend_from_slice(&buf[..n]) } }
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                }
            } else {
                let _ = s.read_to_end(&mut sink).await;
            }
        })
        .await;
        assert!(
            read.is_ok() && start.elapsed() < Duration::from_secs(5),
            "trickle={trickle}: held for {:?}",
            start.elapsed()
        );
    }
}

#[tokio::test]
async fn health_is_told_with_the_offer() {
    let mut cfg = test_config();
    cfg.limits.servers = 2;
    let r = start_relay(cfg.clone()).await;
    let h = r.health();
    assert!(h.state == "ok" && h.load == 0, "an empty relay: {h:?}");
    let srv = node(2);
    let res = srv.register(&r, &req(TEST_KEY, &[])).await;
    assert!(
        res.ok && res.offer.health.is_some(),
        "registration: {res:?}"
    );
    r.core.forget_health();
    let h = r.health();
    assert!(h.state == "ok" && h.load == 50, "one server of two: {h:?}");
    let mut s = srv.open(r.peer_id(), PROTO_INFO).await.unwrap();
    let o: Offer = read_message(&mut s, MAX_ANSWER).await.unwrap();
    assert_eq!(o.health.map(|h| h.load), Some(50), "relay-info");
    let i = http::route(&r.core, &Req::new("GET", "/info"));
    let v: serde_json::Value = serde_json::from_slice(&i.body).unwrap();
    assert_eq!(v["offer"]["health"]["state"], "ok");
    // The static offer doesn't carry it: it changes.
    assert!(wittyrelay::service::offer_of(&cfg).health.is_none());
    let res = node(3).register(&r, &req(TEST_KEY, &[])).await;
    assert!(res.ok, "second server: {res:?}");
    let h = r.core.health_with(0);
    assert!(
        h.state == "full" && h.load == 100,
        "two servers of two: {h:?}"
    );
}

#[tokio::test]
async fn network_use_counts_without_addresses() {
    let mut cfg = test_config();
    cfg.limits.per_ip = 2;
    let r = start_relay(cfg.clone()).await;
    let keep: Vec<_> = (2u8..4).map(node).collect();
    for n in &keep {
        let res = n.register(&r, &req(TEST_KEY, &[])).await;
        assert!(res.ok, "{res:?}");
    }
    let s = r.snapshot();
    let n = &s.networks;
    assert!(
        n.servers_max == 2
            && n.with_servers == 1
            && n.busiest_servers == 2
            && n.servers_at_max == 1,
        "servers per network: {n:?}"
    );
    assert!(
        n.conns_max == cfg.per_address()
            && n.with_conns == 1
            && n.busiest_conns >= 2
            && n.register_per_minute == cfg.limits.register_per_minute,
        "connections per address: {n:?}"
    );
    assert!(
        s.conns.open >= 2
            && s.conns.inbound >= 2
            && s.conns.budget == cfg.conn_budget()
            && s.conns.memory_max == cfg.limits.memory_mib,
        "{:?}",
        s.conns
    );
    let b = serde_json::to_string(&s).unwrap();
    assert!(
        !b.contains("127.0.0.1"),
        "the snapshot shows an address: {b}"
    );
}

#[tokio::test]
async fn snapshot_hides_who_registered() {
    let r = start_relay(test_config()).await;
    let (srv, dev) = (node(2), node(3));
    let mut rq = req(TEST_KEY, &[dev.id]);
    rq.name = "Sam's server".into();
    assert!(srv.register(&r, &rq).await.ok);
    let s = r.snapshot();
    assert!(
        s.servers == 1 && s.registered.len() == 1,
        "servers {}, registered {:?}",
        s.servers,
        s.registered
    );
    let got = &s.registered[0];
    assert!(
        got.id.starts_with("srv-") && got.id.len() == 10 && got.devices == 1,
        "registered: {got:?}"
    );
    let all = serde_json::to_string(&s).unwrap();
    for secret in [
        srv.id.to_string(),
        wittyrelay::service::short(&srv.id.to_string()),
        "Sam's server".into(),
        TEST_KEY.to_string(),
        dev.id.to_string(),
    ] {
        assert!(!all.contains(&secret), "the snapshot shows {secret:?}");
    }
    assert!(
        s.version == wittyrelay::VERSION
            && s.ready
            && s.offer.servers == test_config().limits.servers
    );
    assert_eq!(
        r.snapshot().registered[0].id,
        got.id,
        "a short ID changed within one run"
    );
}

/// What a server calls itself is kept, logged and counted as plain text only.
#[tokio::test]
async fn registration_names_are_cleaned_on_the_wire() {
    let r = start_relay(test_config()).await;
    let a = node(2);
    let mut rq = req(TEST_KEY, &[]);
    rq.name = format!("Home\u{202e}\x1b[31mevil\x00{}", "é".repeat(40));
    assert!(a.register(&r, &rq).await.ok);
    let got = r.core.registry.servers.lock().unwrap()[&a.id].name.clone();
    assert!(
        got.len() <= 60 && !got.contains(['\u{202e}', '\x1b', '\0']) && got.starts_with("Home"),
        "kept as {got:?}"
    );
}

#[tokio::test]
async fn a_bad_registration_is_answered_bad() {
    let r = start_relay(test_config()).await;
    let a = node(2);
    a.connect(&r).await;
    let mut s = a.open(r.peer_id(), PROTO_REGISTER).await.unwrap();
    s.write_all(&[0xff, 0xff, 0xff, 0xff]).await.unwrap();
    let res: RegisterResponse = read_message(&mut s, MAX_ANSWER).await.unwrap();
    assert!(!res.ok && res.reason == "bad", "{res:?}");
    assert_eq!(r.core.m.refusals().get("bad"), Some(&1));
}

#[tokio::test]
async fn the_relay_is_reachable_over_quic_too() {
    let r = start_relay(test_config()).await;
    // A node with QUIC of its own.
    let key = keypair(7);
    let mut swarm = libp2p::SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_quic()
        .with_behaviour(|_| libp2p::ping::Behaviour::default())
        .unwrap()
        .build();
    use futures::StreamExt;
    swarm.dial(quic_addr(&r)).unwrap();
    let ok = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let libp2p::swarm::SwarmEvent::ConnectionEstablished { peer_id, .. } =
                swarm.select_next_some().await
            {
                return peer_id;
            }
        }
    })
    .await
    .expect("connected over QUIC");
    assert_eq!(ok, r.peer_id());
}

/// Limits change while the relay runs: the next circuit, registration and
/// renewal obey the new ones, and a circuit already open is left alone.
#[tokio::test]
async fn limits_change_without_a_restart() {
    let mut cfg = test_config();
    cfg.limits.circuits = 1;
    cfg.limits.servers = 1;
    let r = start_relay(cfg.clone()).await;
    let (srv, dev1, dev2, other) = (node(2), node(3), node(4), node(5));
    srv.serve_echo();
    assert!(
        srv.register(&r, &req(TEST_KEY, &[dev1.id, dev2.id]))
            .await
            .ok
    );
    srv.reserve(&r).await.unwrap();
    // Circuit one is open and in use.
    let mut s1 = dev1
        .open_echo_via(&tcp_addr(&r), srv.id)
        .await
        .expect("the first circuit");
    s1.write_all(b"one").await.unwrap();
    let mut buf = [0u8; 3];
    s1.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"one");
    assert!(
        dev2.through(&r, srv.id, 1024).await.is_err(),
        "a second circuit got through a limit of one"
    );
    let res = other.register(&r, &req(TEST_KEY, &[])).await;
    assert!(!res.ok && res.reason == "full", "a second server: {res:?}");

    // A reload: two circuits a server, two servers, a slower speed, another key.
    let mut next = cfg.clone();
    next.limits.circuits = 2;
    next.limits.servers = 2;
    next.limits.kbps = 4000;
    next.name = "Renamed".into();
    next.keys = vec!["another-access-key-0123456789".into()];
    r.core.apply(&next).expect("the new limits are taken");
    let o = r.current_offer();
    assert!(
        o.kbps == 4000 && o.circuits == 2 && o.servers == 2 && o.name == "Renamed",
        "servers are told the new limits: {o:?}"
    );
    dev2.through(&r, srv.id, 1024)
        .await
        .expect("the next circuit obeys the new limit");
    // The circuit that was open is untouched.
    s1.write_all(b"two").await.unwrap();
    s1.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"two", "the open circuit was cut");
    let res = other.register(&r, &req(TEST_KEY, &[])).await;
    assert!(
        !res.ok && res.reason == "key",
        "the old key still works: {res:?}"
    );
    let res = other
        .register(&r, &req("another-access-key-0123456789", &[]))
        .await;
    assert!(res.ok, "the new key and the new server limit: {res:?}");
    let bad = Config {
        access: "anyone".into(),
        ..Config::default()
    };
    assert!(
        r.snapshot().servers == 2 && r.core.apply(&bad).is_err(),
        "a reload that wouldn't start is refused and changes nothing"
    );
    assert_eq!(r.current_offer().circuits, 2);
}

/// Two servers: what each carried and holds open is told apart, and stopping
/// one ends its circuits and keeps it out, across a restart, and leaves the other.
#[tokio::test]
async fn usage_is_kept_per_server_and_one_can_be_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.data_dir = dir.path().display().to_string();
    let r = start_relay(cfg.clone()).await;
    let (a, b, dev) = (node(2), node(3), node(4));
    a.serve_echo();
    b.serve_echo();
    for s in [&a, &b] {
        assert!(s.register(&r, &req(TEST_KEY, &[dev.id])).await.ok);
        s.reserve(&r).await.unwrap();
    }
    let mut s1 = dev.open_echo_via(&tcp_addr(&r), a.id).await.unwrap();
    s1.write_all(&[7u8; 4000]).await.unwrap();
    let mut buf = vec![0u8; 4000];
    s1.read_exact(&mut buf).await.unwrap();
    let snap = r.snapshot();
    let (ua, ub): (Vec<_>, Vec<_>) = snap
        .registered
        .iter()
        .partition(|s| s.circuits == 1 && s.bytes >= 8000);
    assert!(
        ua.len() == 1 && ub.len() == 1 && ub[0].circuits == 0 && ub[0].bytes == 0,
        "one server carried the bytes and holds the circuit, the other nothing: {:?}",
        snap.registered
    );
    let anon = ua[0].id.clone();
    let other_anon = ub[0].id.clone();

    r.core.block(&anon, true).unwrap();
    let snap = r.snapshot();
    assert!(
        snap.registered.len() == 1
            && snap.registered[0].id == other_anon
            && snap.blocked == [anon.clone()],
        "{snap:?}"
    );
    // Its open circuit ends at the next write.
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if s1.write_all(&[1u8; 64]).await.is_err() || s1.read(&mut buf).await.unwrap_or(0) == 0
            {
                return;
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "a stopped server's circuit stayed open");
    let res = a.register(&r, &req(TEST_KEY, &[dev.id])).await;
    assert!(!res.ok && res.reason == "blocked", "{res:?}");
    dev.through(&r, b.id, 1024)
        .await
        .expect("the other server is still served");
    assert!(
        r.core.block("srv-000000", true).is_err() && r.core.block("srv-000000", false).is_err(),
        "an unknown server"
    );
    r.close().await;
    drop((a, b, dev));

    // Kept across a restart.
    let r2 = start_relay(cfg).await;
    let a = node(2);
    let dev = node(4);
    let res = a.register(&r2, &req(TEST_KEY, &[dev.id])).await;
    assert!(
        !res.ok && res.reason == "blocked",
        "after a restart: {res:?}"
    );
    let id = r2.snapshot().blocked[0].clone();
    r2.core.block(&id, false).unwrap();
    assert!(a.register(&r2, &req(TEST_KEY, &[dev.id])).await.ok);
    assert!(r2.snapshot().blocked.is_empty());
}

#[tokio::test]
async fn an_invitations_key_gets_little_and_never_keeps_devices_out() {
    let mut cfg = test_config();
    cfg.limits.circuits = 4;
    let r = start_relay(cfg).await;
    let (srv, dev) = (node(2), node(3));
    srv.serve_echo();
    let guests = [node(4), node(5), node(6)];
    let mut rq = req(TEST_KEY, &[dev.id]);
    rq.invites = guests.iter().map(|g| g.id.to_string()).collect();
    assert!(srv.register(&r, &rq).await.ok);
    srv.reserve(&r).await.unwrap();
    // Enough to show an invitation, and no film.
    guests[2].through(&r, srv.id, 16 << 10).await.unwrap();
    guests[2]
        .through(&r, srv.id, 2 << 20)
        .await
        .expect_err("an invitation's key got two megabytes through");
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Half of the server's circuits, and not one more.
    let at = tcp_addr(&r);
    let one = guests[0].open_echo_via(&at, srv.id).await.unwrap();
    let two = guests[1].open_echo_via(&at, srv.id).await.unwrap();
    assert!(guests[2].open_echo_via(&at, srv.id).await.is_err());
    dev.through(&r, srv.id, 2 << 20)
        .await
        .expect("a device was kept out");
    drop((one, two));
}

/// A relay for everybody: no code, a puzzle first, an amount a month, slow after it, and only introductions once the
/// whole relay had its month.
#[tokio::test]
async fn a_public_relay_holds_itself_to_amounts() {
    use wittyrelay::public::{GB, Public};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config();
    cfg.for_everybody = true;
    cfg.limits.register_per_minute = 100;
    cfg.data_dir = dir.path().display().to_string();
    let r = start_relay(cfg).await;
    let desk = &r.core.registry.public;
    desk.bits.store(8, std::sync::atomic::Ordering::Relaxed);
    let (srv, late, dev) = (node(2), node(3), node(4));
    srv.serve_echo();
    let res = srv.register(&r, &req("", &[dev.id])).await;
    assert_eq!(res.reason, "key", "a relay that isn't public let one in");
    let public = Public {
        on: true,
        name: "Example relay".into(),
        contact: "relay@example.com".into(),
        ..Public::default()
    };
    r.core.set_public(public.clone()).unwrap();

    let mut ask = req("", &[dev.id]);
    let res = srv.register(&r, &ask).await;
    assert_eq!(res.reason, "puzzle", "{res:?}");
    ask.proof = res.puzzle.unwrap().solve().unwrap().to_string();
    let res = srv.register(&r, &ask).await;
    assert!(res.ok, "{res:?}");
    assert_eq!(res.standing.unwrap().most_mb, 10_000);
    let about = res.offer.public.unwrap();
    assert_eq!(about.contact, "relay@example.com");
    // Somebody else's answer is no use.
    assert_eq!(late.register(&r, &ask).await.reason, "puzzle");
    srv.reserve(&r).await.unwrap();
    dev.through(&r, srv.id, 64 << 10).await.unwrap();

    // Its month is used up: slow, and its owner is told.
    let used = r.core.m.usage.of(&srv.id);
    used.bytes
        .fetch_add(10 * GB, std::sync::atomic::Ordering::Relaxed);
    r.core.registry.count();
    assert!(used.is_slow());
    let standing = srv.register(&r, &ask).await.standing.unwrap();
    assert_eq!(standing.slow_kbps, 500);
    let took = dev.through(&r, srv.id, 100 << 10).await.unwrap();
    assert!(took > Duration::from_secs(1), "200 kB took {took:?}");

    // One with a code is nobody's guest: no amount holds it.
    let friend = node(5);
    assert!(
        friend
            .register(&r, &req(TEST_KEY, &[]))
            .await
            .standing
            .is_none()
    );

    // The whole relay's month is used up: a little to find each other, no film.
    r.core
        .set_public(Public {
            total_gb: 5,
            ..public.clone()
        })
        .unwrap();
    assert!(desk.introduces_only());
    dev.through(&r, srv.id, 10 << 10).await.unwrap();
    assert!(dev.through(&r, srv.id, 2 << 20).await.is_err());

    // No new ones; those it knows go on. Then nobody at all.
    r.core
        .set_public(Public {
            closed: true,
            ..public.clone()
        })
        .unwrap();
    assert_eq!(late.register(&r, &req("", &[])).await.reason, "closed");
    assert!(srv.register(&r, &ask).await.ok);
    r.core
        .set_public(Public {
            stopped: true,
            ..public
        })
        .unwrap();
    assert!(dev.through(&r, srv.id, 1024).await.is_err());
    assert_eq!(srv.register(&r, &ask).await.reason, "stopped");

    // What was used is kept, and names nobody.
    desk.keep();
    let kept = std::fs::read_to_string(dir.path().join("month.json")).unwrap();
    assert!(!kept.contains(&srv.id.to_string()) && !kept.contains("127.0.0.1"));
    let again =
        wittyrelay::public::PublicDesk::open(&dir.path().display().to_string(), b"k").unwrap();
    assert!(again.used(&srv.id) >= 10 * GB);
}

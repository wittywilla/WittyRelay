// SPDX-License-Identifier: MIT
// Copyright WittyWilla and contributors

//! Whoever reads a stream learns that its connection was closed, also when this side closed it.

use std::time::Duration;

use futures::{AsyncReadExt as _, StreamExt as _};
use libp2p::{
    Multiaddr, StreamProtocol, Swarm, SwarmBuilder, noise, swarm::SwarmEvent, tcp, yamux,
};
use libp2p_stream::Behaviour;

const PROTO: StreamProtocol = StreamProtocol::new("/ends/1");

fn node() -> Swarm<Behaviour> {
    SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )
        .unwrap()
        .with_behaviour(|_| Behaviour::new())
        .unwrap()
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
        .build()
}

#[tokio::test]
async fn both_sides_learn_that_this_one_closed_the_connection() {
    let (mut near, mut far) = (node(), node());
    let far_id = *far.local_peer_id();
    far.listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .unwrap();
    let at: Multiaddr = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = far.select_next_some().await {
            break address;
        }
    };
    let mut came = far.behaviour().new_control().accept(PROTO).unwrap();
    let mut control = near.behaviour().new_control();
    near.dial(at.with_p2p(far_id).unwrap()).unwrap();
    tokio::spawn(async move { while far.next().await.is_some() {} });
    let (close, mut closes) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = near.next() => {}
                Ok(()) = &mut closes => { let _ = near.disconnect_peer_id(far_id); }
            }
        }
    });
    let both = async {
        let mut here = control.open_stream(far_id, PROTO).await.unwrap();
        let (_, mut there) = came.next().await.unwrap();
        let read = tokio::spawn(async move { here.read(&mut [0; 8]).await });
        // It waits for data by now.
        tokio::time::sleep(Duration::from_millis(100)).await;
        close.send(()).unwrap();
        assert!(!matches!(read.await.unwrap(), Ok(1..)));
        assert!(!matches!(there.read(&mut [0; 8]).await, Ok(1..)));
    };
    tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("nobody told the reader");
}

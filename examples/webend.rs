// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! An answering end for a browser on this computer, on 127.0.0.1 only: `testbed/web/safari.sh` tries Safari's engine
//! with it. It knows nobody and keeps nothing. It answers every request with as many bytes as the path says
//! (`/big?30000000`), and prints its address and its ID.

use std::time::Duration;

use futures::{AsyncReadExt as _, AsyncWriteExt as _, StreamExt as _};
use libp2p::{StreamProtocol, SwarmBuilder, identity::Keypair, swarm::SwarmEvent};
use wittyrelay_flow::Flow;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = Keypair::generate_ed25519();
    let id = key.public().to_peer_id();
    let hash = wittyrelay::web::certhash(&key)?;
    let (web, share, _) = wittyrelay::web::transport(&key)?;
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_other_transport(|key| wittyrelay::quic::transport(key, Some(share)))?
        .with_other_transport(|_| web)?
        .with_behaviour(|_| libp2p_stream::Behaviour::new())?
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
        .build();
    let mut coming = swarm
        .behaviour()
        .new_control()
        .accept(StreamProtocol::new("/wittymedia/web/1.0.0"))?;
    tokio::spawn(async move {
        while let Some((_, stream)) = coming.next().await {
            tokio::spawn(answer(Flow::new(stream)));
        }
    });
    swarm.listen_on("/ip4/127.0.0.1/udp/18491/quic-v1".parse()?)?;
    swarm.listen_on("/ip4/127.0.0.1/udp/18491/webrtc-direct".parse()?)?;
    println!("/ip4/127.0.0.1/udp/18491/webrtc-direct/certhash/{hash}/p2p/{id} {id}");
    loop {
        match swarm.select_next_some().await {
            SwarmEvent::NewListenAddr { .. } => {}
            other => eprintln!("{other:?}"),
        }
    }
}

async fn answer(mut stream: Flow<libp2p_stream::Stream>) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut piece = vec![0; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut piece).await?;
        if n == 0 || head.len() > 65536 {
            return Ok(());
        }
        head.extend_from_slice(&piece[..n]);
    }
    let head = String::from_utf8_lossy(&head);
    let wanted = head.split(' ').nth(1).and_then(|p| p.split_once('?'));
    let mut left: usize = wanted.and_then(|(_, n)| n.parse().ok()).unwrap_or(2);
    let start = format!("HTTP/1.1 200 OK\r\nContent-Length: {left}\r\n\r\n");
    stream.write_all(start.as_bytes()).await?;
    let block = vec![7; 65536];
    while left > 0 {
        let n = left.min(block.len());
        stream.write_all(&block[..n]).await?;
        left -= n;
    }
    stream.close().await
}

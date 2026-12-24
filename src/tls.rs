// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! TCP that is TLS from its first byte, as `/ip4/…/tcp/443/tls`: for hotels, offices and schools that let nothing
//! out but the web. libp2p's own TCP agrees on its encryption in the open first, which such a network cuts off.
//!
//! The certificate is libp2p's: made from the node's own key, so each end proves its ID to the other and no
//! authority, name or renewal is needed.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use libp2p::core::muxing::StreamMuxerBox;
use libp2p::core::transport::{Boxed, DialOpts, ListenerId, TransportError, TransportEvent};
use libp2p::core::upgrade::{InboundConnectionUpgrade, OutboundConnectionUpgrade};
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use libp2p::{Multiaddr, PeerId, Transport, tcp, tls, yamux};

/// The longest a connection may take to prove who it is: one that says nothing holds nothing up.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// An address of this transport: `/tcp/<port>/tls`, with or without an ID after it.
pub fn is_tls(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| matches!(p, Protocol::Tls))
}

/// The address without its `/tls`, or `None` when it isn't one of this transport's.
fn bare(addr: &Multiaddr) -> Option<Multiaddr> {
    let mut out = Multiaddr::empty();
    let mut found = false;
    let mut after_tcp = false;
    for p in addr.iter() {
        match p {
            Protocol::Tls if after_tcp && !found => found = true,
            // A web socket or anything else inside the TLS is another transport.
            Protocol::P2p(_) if found => return Some(out),
            _ if found => return None,
            other => {
                after_tcp = matches!(other, Protocol::Tcp(_));
                out.push(other);
            }
        }
    }
    found.then_some(out)
}

/// The transport, for a node with this key.
pub fn transport(key: &Keypair) -> Result<Boxed<(PeerId, StreamMuxerBox)>, String> {
    let config = tls::Config::new(key).map_err(|e| e.to_string())?;
    Ok(Tls {
        tcp: tcp::tokio::Transport::new(tcp::Config::default().nodelay(true)),
        config: Arc::new(config),
    }
    .boxed())
}

struct Tls {
    tcp: tcp::tokio::Transport,
    config: Arc<tls::Config>,
}

type Up = BoxFuture<'static, io::Result<(PeerId, StreamMuxerBox)>>;

fn shake(
    config: Arc<tls::Config>,
    stream: impl Future<Output = io::Result<tcp::tokio::TcpStream>> + Send + 'static,
    dialer: bool,
) -> Up {
    let shaking = async move {
        let stream = stream.await?;
        let config = (*config).clone();
        let info = "/tls/1.0.0";
        let (peer, stream) = if dialer {
            config.upgrade_outbound(stream, info).await
        } else {
            config.upgrade_inbound(stream, info).await
        }
        .map_err(io::Error::other)?;
        // Both ends know what follows: no more words about it.
        let muxer = if dialer {
            yamux::Config::default()
                .upgrade_outbound(stream, "/yamux/1.0.0")
                .await
        } else {
            yamux::Config::default()
                .upgrade_inbound(stream, "/yamux/1.0.0")
                .await
        }
        .map_err(io::Error::other)?;
        Ok((peer, StreamMuxerBox::new(muxer)))
    };
    async move {
        tokio::time::timeout(HANDSHAKE, shaking)
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
    }
    .boxed()
}

impl Transport for Tls {
    type Output = (PeerId, StreamMuxerBox);
    type Error = io::Error;
    type ListenerUpgrade = Up;
    type Dial = Up;

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<io::Error>> {
        let Some(tcp) = bare(&addr) else {
            return Err(TransportError::MultiaddrNotSupported(addr));
        };
        self.tcp.listen_on(id, tcp)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.tcp.remove_listener(id)
    }

    fn dial(&mut self, addr: Multiaddr, opts: DialOpts) -> Result<Up, TransportError<io::Error>> {
        let Some(tcp) = bare(&addr) else {
            return Err(TransportError::MultiaddrNotSupported(addr));
        };
        // Two ends that make a hole in their routers dial at the same moment: one of them then answers.
        let dialer = opts.role.is_dialer();
        Ok(shake(
            self.config.clone(),
            self.tcp.dial(tcp, opts)?,
            dialer,
        ))
    }

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransportEvent<Up, io::Error>> {
        let config = self.config.clone();
        Pin::new(&mut self.tcp).poll(cx).map(|event| {
            let with = |a: Multiaddr| a.with(Protocol::Tls);
            match event {
                TransportEvent::NewAddress {
                    listener_id,
                    listen_addr,
                } => TransportEvent::NewAddress {
                    listener_id,
                    listen_addr: with(listen_addr),
                },
                TransportEvent::AddressExpired {
                    listener_id,
                    listen_addr,
                } => TransportEvent::AddressExpired {
                    listener_id,
                    listen_addr: with(listen_addr),
                },
                TransportEvent::Incoming {
                    listener_id,
                    upgrade,
                    local_addr,
                    send_back_addr,
                } => TransportEvent::Incoming {
                    listener_id,
                    upgrade: shake(config, upgrade, false),
                    local_addr: with(local_addr),
                    send_back_addr: with(send_back_addr),
                },
                TransportEvent::ListenerClosed {
                    listener_id,
                    reason,
                } => TransportEvent::ListenerClosed {
                    listener_id,
                    reason,
                },
                TransportEvent::ListenerError { listener_id, error } => {
                    TransportEvent::ListenerError { listener_id, error }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tls_straight_after_tcp_is_this_transports() {
        let a = |s: &str| s.parse::<Multiaddr>().unwrap();
        assert_eq!(
            bare(&a("/ip4/1.2.3.4/tcp/443/tls")),
            Some(a("/ip4/1.2.3.4/tcp/443"))
        );
        assert_eq!(bare(&a("/ip4/1.2.3.4/tcp/443")), None);
        assert_eq!(bare(&a("/ip4/1.2.3.4/tcp/443/tls/ws")), None);
        assert_eq!(bare(&a("/ip4/1.2.3.4/udp/443/quic-v1")), None);
    }
}

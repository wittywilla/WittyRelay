//! One UDP port for two protocols: QUIC, and WebRTC for browsers.
//!
//! Their datagrams never look alike (RFC 9443): the first byte of a QUIC packet is 64 or more, those of STUN and DTLS,
//! which WebRTC is made of, are below. Quinn reads the socket; what isn't QUIC goes to whoever asked for it.

use std::{
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};

use futures::channel::mpsc;
pub use quinn::{AsyncUdpSocket, udp};
use quinn::{
    UdpPoller,
    udp::{RecvMeta, Transmit},
};

/// How many datagrams may wait to be read; more are lost, as on any full line.
const WAITING: usize = 512;

/// A datagram that isn't QUIC.
#[derive(Debug)]
pub struct Datagram {
    pub from: SocketAddr,
    /// The address of this computer it was sent to, where the system says.
    pub to: Option<IpAddr>,
    pub data: Vec<u8>,
}

/// The socket of a listener, with everything it receives that isn't QUIC.
#[derive(Debug)]
pub struct Shared {
    pub socket: Arc<dyn AsyncUdpSocket>,
    pub local: SocketAddr,
    pub datagrams: mpsc::Receiver<Datagram>,
}

#[derive(Debug)]
struct Split {
    inner: Arc<dyn AsyncUdpSocket>,
    others: std::sync::Mutex<mpsc::Sender<Datagram>>,
}

pub(crate) fn split(
    inner: Arc<dyn AsyncUdpSocket>,
) -> io::Result<(Arc<dyn AsyncUdpSocket>, Shared)> {
    let (tx, datagrams) = mpsc::channel(WAITING);
    let shared = Shared {
        local: inner.local_addr()?,
        socket: inner.clone(),
        datagrams,
    };
    Ok((
        Arc::new(Split {
            inner,
            others: tx.into(),
        }),
        shared,
    ))
}

impl AsyncUdpSocket for Split {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let n = ready!(self.inner.poll_recv(cx, bufs, meta))?;
        for (buf, m) in bufs.iter().zip(meta.iter_mut()).take(n) {
            if m.len == 0 || buf[0] >= 64 {
                continue;
            }
            let mut others = self.others.lock().unwrap_or_else(|e| e.into_inner());
            for data in buf[..m.len].chunks(m.stride.max(1)) {
                let _ = others.try_send(Datagram {
                    from: m.addr,
                    to: m.dst_ip,
                    data: data.to_vec(),
                });
            }
            // Quinn skips what is empty.
            m.len = 0;
        }
        Poll::Ready(Ok(n))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }
}

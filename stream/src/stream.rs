// SPDX-License-Identifier: MIT
// Copyright WittyWilla and contributors

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use futures::{
    AsyncRead, AsyncWrite, FutureExt as _,
    channel::oneshot::{Receiver, Sender, channel},
    future::Shared,
};

/// Dropped with the connection it belongs to.
pub(crate) struct Lasts {
    _held: Sender<()>,
    over: Shared<Receiver<()>>,
}

impl Lasts {
    pub(crate) fn new() -> Self {
        let (_held, over) = channel();
        Self {
            _held,
            over: over.shared(),
        }
    }

    pub(crate) fn stream(&self, inner: libp2p_swarm::Stream) -> Stream {
        Stream {
            inner,
            read_over: self.over.clone(),
            write_over: self.over.clone(),
        }
    }
}

/// A stream that ends with its connection, whichever side closes it.
///
/// yamux 0.14 tells its streams when the other side closes the connection, and says nothing to them when this side
/// does: whoever was reading would wait for ever.
#[derive(Debug)]
pub struct Stream {
    inner: libp2p_swarm::Stream,
    // One each, for whoever reads and whoever writes may be two.
    read_over: Shared<Receiver<()>>,
    write_over: Shared<Receiver<()>>,
}

/// What came before the end is still read: only who would have to wait learns of it.
fn unless_over<T>(
    now: Poll<io::Result<T>>,
    over: &mut Shared<Receiver<()>>,
    cx: &mut Context<'_>,
) -> Poll<io::Result<T>> {
    // Once it was said it isn't asked again.
    if now.is_pending() && (over.peek().is_some() || over.poll_unpin(cx).is_ready()) {
        return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
    }
    now
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let now = Pin::new(&mut self.inner).poll_read(cx, buf);
        unless_over(now, &mut self.read_over, cx)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let now = Pin::new(&mut self.inner).poll_write(cx, buf);
        unless_over(now, &mut self.write_over, cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let now = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        unless_over(now, &mut self.write_over, cx)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let now = Pin::new(&mut self.inner).poll_flush(cx);
        unless_over(now, &mut self.write_over, cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let now = Pin::new(&mut self.inner).poll_close(cx);
        unless_over(now, &mut self.write_over, cx)
    }
}

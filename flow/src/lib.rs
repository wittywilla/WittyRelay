// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A stream whose reader sets the pace.
//!
//! A browser hands a page everything a WebRTC data channel receives, as fast as it comes, whether anybody reads it or
//! not: a paused film would fill the page's memory. Here a writer sends no more than the reader allowed, and the reader
//! allows more as it reads. Both ends speak this inside the stream.
//!
//! A frame is a kind and four bytes, the highest first: `0` that many bytes follow, `1` that many more may be sent,
//! `2` nothing more comes (the four bytes are zero).

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, Waker, ready},
};

use futures::{AsyncRead, AsyncWrite};

/// What may be under way unread at the start, and after.
pub const WINDOW: u32 = 2 * 1024 * 1024;
/// The most in one frame.
const PIECE: usize = 16 * 1024 - 32;
const HEAD: usize = 5;

#[derive(Debug, Clone, Copy)]
enum Reading {
    Head,
    /// Of a data frame, this much is still to come.
    Data(u32),
    End,
}

/// Any stream, with a reader that sets the pace. See the crate's description.
#[derive(Debug)]
pub struct Flow<S> {
    io: S,
    reading: Reading,
    head: [u8; HEAD],
    head_len: usize,
    /// Read and not yet allowed again.
    owed: u32,
    /// What the other end may still send.
    theirs: u32,
    /// What may still be sent.
    ours: u32,
    out: Vec<u8>,
    out_at: usize,
    closed: bool,
    /// Leave was given, and the stream below may still hold it back.
    unsent: bool,
    /// Who waits to be allowed to write. Only reading finds out.
    writer: Option<Waker>,
    /// And who waits for data, which a writer looking for leave may come upon.
    reader: Option<Waker>,
}

fn broken(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Flow<S> {
    /// Both ends must wrap the stream.
    pub fn new(io: S) -> Self {
        Flow {
            io,
            reading: Reading::Head,
            head: [0; HEAD],
            head_len: 0,
            owed: 0,
            theirs: WINDOW,
            ours: WINDOW,
            out: Vec::new(),
            out_at: 0,
            closed: false,
            unsent: false,
            writer: None,
            reader: None,
        }
    }

    fn frame(&mut self, kind: u8, n: u32) {
        self.out.push(kind);
        self.out.extend(n.to_be_bytes());
    }

    fn drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.out_at < self.out.len() {
            let n = ready!(Pin::new(&mut self.io).poll_write(cx, &self.out[self.out_at..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.out_at += n;
        }
        self.out.clear();
        self.out_at = 0;
        Poll::Ready(Ok(()))
    }

    /// Gets out what was allowed, as far as it goes now.
    fn hurry(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.out_at < self.out.len() || self.unsent {
            let sent = match self.drain(cx) {
                Poll::Ready(Ok(())) => Pin::new(&mut self.io).poll_flush(cx),
                other => other,
            };
            match sent {
                Poll::Ready(Ok(())) => self.unsent = false,
                Poll::Ready(e) => return e,
                Poll::Pending => {}
            }
        }
        Ok(())
    }

    /// Reads frames up to the next data or the end. `true` while there is data to come.
    fn next(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<bool>> {
        loop {
            match self.reading {
                Reading::End => return Poll::Ready(Ok(false)),
                Reading::Data(_) => return Poll::Ready(Ok(true)),
                Reading::Head => {}
            }
            let n = ready!(Pin::new(&mut self.io).poll_read(cx, &mut self.head[self.head_len..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            self.head_len += n;
            if self.head_len < HEAD {
                continue;
            }
            self.head_len = 0;
            let [kind, n @ ..] = self.head;
            let n = u32::from_be_bytes(n);
            match kind {
                0 => {
                    self.theirs = self
                        .theirs
                        .checked_sub(n)
                        .ok_or_else(|| broken("more than was allowed"))?;
                    if n > 0 {
                        self.reading = Reading::Data(n);
                    }
                }
                1 => {
                    self.ours = self
                        .ours
                        .checked_add(n)
                        .ok_or_else(|| broken("too much allowed"))?;
                    if let Some(w) = self.writer.take() {
                        w.wake();
                    }
                }
                2 => self.reading = Reading::End,
                _ => return Poll::Ready(Err(broken("an unknown frame"))),
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Flow<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        // What was allowed must get out even when nobody writes here.
        this.hurry(cx)?;
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        this.reader = Some(cx.waker().clone());
        if !ready!(this.next(cx))? {
            return Poll::Ready(Ok(0));
        }
        let Reading::Data(left) = this.reading else {
            return Poll::Ready(Ok(0));
        };
        let most = buf.len().min(left as usize);
        let n = ready!(Pin::new(&mut this.io).poll_read(cx, &mut buf[..most]))?;
        if n == 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        let left = left - n as u32;
        this.reading = if left == 0 {
            Reading::Head
        } else {
            Reading::Data(left)
        };
        this.owed += n as u32;
        if this.owed >= WINDOW / 4 && !this.closed {
            let owed = std::mem::take(&mut this.owed);
            this.theirs += owed;
            this.frame(1, owed);
            this.unsent = true;
            this.hurry(cx)?;
        }
        Poll::Ready(Ok(n))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Flow<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        ready!(this.drain(cx))?;
        if this.closed {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if this.ours == 0 {
            // Leave is given between the other end's data. While that waits to be read here, whoever reads finds it.
            this.writer = Some(cx.waker().clone());
            if let Poll::Ready(more) = this.next(cx) {
                if let Some(r) = this.reader.take() {
                    r.wake();
                }
                more?;
            }
            if this.ours == 0 {
                return match this.reading {
                    Reading::End => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                    _ => Poll::Pending,
                };
            }
        }
        let n = buf.len().min(PIECE).min(this.ours as usize);
        this.ours -= n as u32;
        this.frame(0, n as u32);
        this.out.extend_from_slice(&buf[..n]);
        // Kept here now: whatever doesn't go out yet does with the next call.
        if let Poll::Ready(Err(e)) = this.drain(cx) {
            return Poll::Ready(Err(e));
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.drain(cx))?;
        Pin::new(&mut this.io).poll_flush(cx)
    }

    /// Says that nothing more comes. The stream below stays open, for the other end may still have something to say.
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.closed {
            this.closed = true;
            this.frame(2, 0);
        }
        ready!(this.drain(cx))?;
        Pin::new(&mut this.io).poll_flush(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{AsyncReadExt, AsyncWriteExt, executor::block_on, future::join};

    /// Two ends of a line that holds little.
    fn line() -> (
        impl AsyncRead + AsyncWrite + Unpin,
        impl AsyncRead + AsyncWrite + Unpin,
    ) {
        use futures::channel::mpsc;
        use std::collections::VecDeque;
        struct End(mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>, VecDeque<u8>);
        impl AsyncRead for End {
            fn poll_read(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                if self.2.is_empty() {
                    match ready!(futures::StreamExt::poll_next_unpin(&mut self.1, cx)) {
                        Some(b) => self.2.extend(b),
                        None => return Poll::Ready(Ok(0)),
                    }
                }
                let n = buf.len().min(self.2.len());
                for b in &mut buf[..n] {
                    *b = self.2.pop_front().unwrap();
                }
                Poll::Ready(Ok(n))
            }
        }
        impl AsyncWrite for End {
            fn poll_write(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                ready!(self.0.poll_ready(cx)).map_err(io::Error::other)?;
                let n = buf.len().min(1000);
                self.0
                    .start_send(buf[..n].to_vec())
                    .map_err(io::Error::other)?;
                Poll::Ready(Ok(n))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let ((a, b), (c, d)) = (mpsc::channel(4), mpsc::channel(4));
        (End(a, d, VecDeque::new()), End(c, b, VecDeque::new()))
    }

    #[test]
    fn everything_arrives_both_ways_at_once() {
        let (a, b) = line();
        let data: Vec<u8> = (0..WINDOW * 3 + 77).map(|i| (i % 251) as u8).collect();
        async fn end(s: impl AsyncRead + AsyncWrite + Unpin, data: Vec<u8>) -> bool {
            let (mut r, mut w) = Flow::new(s).split();
            let write = async {
                w.write_all(&data).await.unwrap();
                w.close().await.unwrap();
            };
            let read = async {
                let (mut got, mut piece) = (Vec::new(), vec![0; 1 << 16]);
                loop {
                    match r.read(&mut piece).await.unwrap() {
                        0 => return got,
                        n => got.extend_from_slice(&piece[..n]),
                    }
                }
            };
            join(write, read).await.1 == data
        }
        assert_eq!(
            block_on(join(end(a, data.clone()), end(b, data))),
            (true, true)
        );
    }

    #[test]
    fn a_writer_waits_for_its_reader() {
        let (a, b) = line();
        let mut a = Flow::new(a);
        let data = vec![7; WINDOW as usize + 1];
        // The other end takes what comes off the line and never says it may be more.
        let swallow = async {
            let mut b = b;
            let mut all = vec![0; 1 << 16];
            while b.read(&mut all).await.is_ok() {}
        };
        let write = async {
            a.write_all(&data[1..]).await.unwrap();
            a.flush().await.unwrap();
            assert!(futures::poll!(a.write(&data[..1])).is_pending());
        };
        block_on(async { futures::future::select(Box::pin(write), Box::pin(swallow)).await });
    }
}

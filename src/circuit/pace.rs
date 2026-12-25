// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! libp2p's relay copies each relayed connection between two streams: the one
//! the device opened to the relay (the hop stream) and the one the relay opens
//! to the server (the stop stream). Writes to both are paced here, so every
//! relayed connection is held to `kbps` each way, and everything together to
//! `total_kbps`. Bytes passed on are counted where they are paced.

use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use futures::io::{AsyncRead, AsyncWrite};
use futures_timer::Delay;

use crate::config::Tap;
use crate::metrics::{Metrics, ServerUse};

/// Paces writes to a rate in bytes per second. At most a quarter of a second's
/// worth is ever saved up, so a burst stays short.
pub struct Bucket {
    rate: f64,
    state: Mutex<BucketState>,
}

struct BucketState {
    have: f64,
    last: Option<Instant>,
}

impl Bucket {
    /// None when there is no limit.
    pub fn new(kbps: i64) -> Option<Arc<Bucket>> {
        if kbps <= 0 {
            return None;
        }
        let rate = kbps as f64 * 1000.0 / 8.0;
        Some(Arc::new(Bucket {
            rate,
            state: Mutex::new(BucketState {
                have: rate / 4.0,
                last: None,
            }),
        }))
    }

    /// Takes `n` bytes and says how long to wait before sending them.
    pub fn take(&self, n: usize) -> Duration {
        self.take_at(n, Instant::now())
    }

    pub fn take_at(&self, n: usize, now: Instant) -> Duration {
        let mut s = self.state.lock().unwrap();
        if let Some(last) = s.last {
            s.have = (s.have + now.saturating_duration_since(last).as_secs_f64() * self.rate)
                .min(self.rate / 4.0);
        }
        s.last = Some(now);
        s.have -= n as f64;
        let short = -s.have;
        if short <= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(short / self.rate)
        }
    }
}

/// What every relayed stream is paced by. The speeds can change while the
/// relay runs: streams made from then on take them, those open keep theirs.
#[derive(Clone)]
pub struct Pacer {
    speeds: Arc<RwLock<Speeds>>,
    metrics: Arc<Metrics>,
    tap: Tap,
}

struct Speeds {
    kbps: i64,
    total_kbps: i64,
    shared: Option<Arc<Bucket>>,
}

impl Pacer {
    pub fn new(kbps: i64, total_kbps: i64, metrics: Arc<Metrics>, tap: Tap) -> Pacer {
        Pacer {
            speeds: Arc::new(RwLock::new(Speeds {
                kbps,
                total_kbps,
                shared: Bucket::new(total_kbps),
            })),
            metrics,
            tap,
        }
    }

    /// Sets the speeds new streams get. The total is a new bucket only when it
    /// changed, so a reload that leaves it alone doesn't refill the one in use.
    pub fn set(&self, kbps: i64, total_kbps: i64) {
        let mut s = self.speeds.write().unwrap();
        s.kbps = kbps;
        if s.total_kbps != total_kbps {
            s.total_kbps = total_kbps;
            s.shared = Bucket::new(total_kbps);
        }
    }

    pub fn usage_of(&self, server: &libp2p::PeerId) -> Arc<ServerUse> {
        self.metrics.usage.of(server)
    }

    /// Paces `s`, and counts what it carries for `server` too.
    pub fn pace<S>(&self, s: S, server: Arc<ServerUse>) -> Paced<S> {
        let sp = self.speeds.read().unwrap();
        Paced {
            inner: s,
            own: Bucket::new(sp.kbps),
            shared: sp.shared.clone(),
            metrics: self.metrics.clone(),
            server,
            tap: self.tap.clone(),
            wait: None,
            paid: None,
        }
    }
}

const CHUNK: usize = 16 << 10;

/// A stream whose writes are paced.
pub struct Paced<S> {
    inner: S,
    own: Option<Arc<Bucket>>,
    shared: Option<Arc<Bucket>>,
    metrics: Arc<Metrics>,
    server: Arc<ServerUse>,
    tap: Tap,
    wait: Option<Delay>,
    /// Bytes already paid for and waited for.
    paid: Option<usize>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Paced<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Paced<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if buf.is_empty() {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        if this.server.blocked.load(Relaxed) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the relay stopped serving this server",
            )));
        }
        if this.paid.is_none() {
            let n = buf.len().min(CHUNK);
            let wait = this
                .own
                .as_ref()
                .map_or(Duration::ZERO, |b| b.take(n))
                .max(this.shared.as_ref().map_or(Duration::ZERO, |b| b.take(n)))
                .max(this.server.wait_for(n));
            this.paid = Some(n);
            if !wait.is_zero() {
                this.wait = Some(Delay::new(wait));
            }
        }
        if let Some(d) = this.wait.as_mut() {
            ready!(Pin::new(d).poll(cx));
            this.wait = None;
        }
        let n = this.paid.unwrap_or(buf.len()).min(buf.len());
        if let Some(tap) = &this.tap.0 {
            tap(&buf[..n]);
        }
        let w = ready!(Pin::new(&mut this.inner).poll_write(cx, &buf[..n]))?;
        this.paid = None;
        this.metrics.bytes.fetch_add(w as i64, Relaxed);
        this.server.bytes.fetch_add(w as i64, Relaxed);
        Poll::Ready(Ok(w))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

use std::future::Future;

impl std::fmt::Debug for Pacer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pacer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_lets_a_quarter_second_through_then_paces() {
        // 800 kbit/s is 100 kB/s: 25 kB saved up.
        let b = Bucket::new(800).unwrap();
        let t0 = Instant::now();
        assert_eq!(b.take_at(20_000, t0), Duration::ZERO);
        let wait = b.take_at(30_000, t0);
        assert!((wait.as_secs_f64() - 0.25).abs() < 1e-6, "{wait:?}");
        assert!(Bucket::new(0).is_none());
    }

    #[test]
    fn new_speeds_reach_streams_made_after_not_those_open() {
        let m = Arc::new(Metrics::new());
        let p = Pacer::new(800, 0, m.clone(), Tap::default());
        let used = m.usage.of(&libp2p::PeerId::random());
        let before = p.pace((), used.clone());
        p.set(1600, 4000);
        let after = p.pace((), used);
        let rate = |s: &Paced<()>| s.own.as_ref().map(|b| b.rate);
        assert_eq!(
            rate(&before),
            Some(100_000.0),
            "a stream open keeps its speed"
        );
        assert_eq!(rate(&after), Some(200_000.0));
        assert!(before.shared.is_none() && after.shared.is_some());
        let shared = after.shared.clone().unwrap();
        p.set(1600, 4000);
        assert!(
            Arc::ptr_eq(
                &shared,
                p.pace((), m.usage.of(&libp2p::PeerId::random()))
                    .shared
                    .as_ref()
                    .unwrap()
            ),
            "a reload that leaves the total alone keeps its bucket"
        );
    }
}

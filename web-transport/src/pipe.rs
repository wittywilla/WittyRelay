// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What a connection's task and its streams share: for every data channel, what came in and what is to go out.

use std::{
    collections::{HashMap, VecDeque},
    io,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
};

use bytes::{Buf, Bytes};
use futures::{AsyncRead, AsyncWrite, channel::oneshot};
use str0m::channel::ChannelId;
use tokio::sync::Notify;

/// How much may wait to go out on one stream before its writer has to wait.
const OUT: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Lane {
    pub(crate) came: VecDeque<Bytes>,
    pub(crate) going: VecDeque<Bytes>,
    going_len: usize,
    /// When it was last its turn to send.
    pub(crate) turn: u64,
    reader: Option<Waker>,
    /// A stream and what is left of it when it was dropped may both be waiting.
    writers: Vec<Waker>,
    /// The other end closed it, or the connection is gone.
    pub(crate) gone: bool,
    /// Nobody here uses it any more: it is closed once everything went out.
    pub(crate) left: bool,
}

#[derive(Default)]
pub(crate) struct Lanes {
    pub(crate) lanes: HashMap<ChannelId, Lane>,
    /// What came in and wasn't read yet, on all lanes.
    pub(crate) unread: usize,
    /// Who waits for a new channel.
    pub(crate) wanted: Vec<oneshot::Sender<Pipe>>,
    pub(crate) over: bool,
    /// The browser has proven who it is.
    pub(crate) proven: bool,
}

/// What a message that waits to be read takes, small ones too.
pub(crate) const EACH: usize = 64;

/// The two sides of a connection meet here.
#[derive(Default)]
pub(crate) struct Meet {
    lanes: Mutex<Lanes>,
    /// Wakes the connection's task.
    pub(crate) call: Notify,
}

impl Meet {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn pipe(self: &Arc<Self>, id: ChannelId) -> Pipe {
        self.lock().lanes.entry(id).or_default();
        Pipe {
            held: Arc::new(Held {
                id,
                meet: self.clone(),
            }),
        }
    }

    /// The connection is over: every stream learns it.
    pub(crate) fn end(&self) {
        let mut all = self.lock();
        all.over = true;
        all.wanted.clear();
        all.lanes.values_mut().for_each(Lane::end);
    }
}

impl Lane {
    pub(crate) fn end(&mut self) {
        self.gone = true;
        self.wake_reader();
        self.wake_writers();
    }

    pub(crate) fn wake_reader(&mut self) {
        if let Some(w) = self.reader.take() {
            w.wake();
        }
    }

    pub(crate) fn wake_writers(&mut self) {
        self.writers.drain(..).for_each(Waker::wake);
    }

    pub(crate) fn sent(&mut self) {
        if let Some(b) = self.going.pop_front() {
            self.going_len -= b.len();
        }
        if self.going_len <= OUT / 2 {
            self.wake_writers();
        }
    }

    fn wait(&mut self, cx: &Context<'_>) {
        if !self.writers.iter().any(|w| w.will_wake(cx.waker())) {
            self.writers.push(cx.waker().clone());
        }
    }
}

struct Held {
    id: ChannelId,
    meet: Arc<Meet>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(lane) = self.meet.lock().lanes.get_mut(&self.id) {
            lane.left = true;
        }
        self.meet.call.notify_one();
    }
}

/// One data channel, read and written like a stream.
#[derive(Clone)]
pub struct Pipe {
    held: Arc<Held>,
}

impl AsyncRead for Pipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut all = self.held.meet.lock();
        let Some(lane) = all.lanes.get_mut(&self.held.id) else {
            return Poll::Ready(Ok(0));
        };
        let (mut n, mut messages) = (0, 0);
        while let Some(first) = lane.came.front_mut() {
            let take = first.len().min(buf.len() - n);
            buf[n..n + take].copy_from_slice(&first[..take]);
            first.advance(take);
            n += take;
            if !first.is_empty() {
                break;
            }
            lane.came.pop_front();
            messages += 1;
        }
        let wait = n == 0 && !lane.gone;
        if wait {
            lane.reader = Some(cx.waker().clone());
        }
        all.unread -= n + messages * EACH;
        if wait {
            return Poll::Pending;
        }
        Poll::Ready(Ok(n))
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut all = self.held.meet.lock();
        let Some(lane) = all.lanes.get_mut(&self.held.id).filter(|l| !l.gone) else {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        };
        if lane.going_len >= OUT {
            lane.wait(cx);
            return Poll::Pending;
        }
        let n = buf.len().min(libp2p_webrtc_utils::MAX_MSG_LEN);
        lane.going.push_back(Bytes::copy_from_slice(&buf[..n]));
        lane.going_len += n;
        drop(all);
        self.held.meet.call.notify_one();
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut all = self.held.meet.lock();
        match all.lanes.get_mut(&self.held.id) {
            Some(lane) if !lane.gone && !lane.going.is_empty() => {
                lane.wait(cx);
                Poll::Pending
            }
            _ => Poll::Ready(Ok(())),
        }
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

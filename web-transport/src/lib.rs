// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Browsers can reach a node too.
//!
//! A page can't open a socket, but it can speak WebRTC, and libp2p's WebRTC Direct needs nothing else: no certificate
//! from anybody, no other server, only the node's address with the hash of its certificate. This is the answering end.
//!
//! One thing is simpler than in libp2p's description of it. There the browser changes its own ICE name to the one it made
//! for this end, which browsers are about to forbid. Nothing here needs that: this end only ever answers checks, and those
//! carry the name and password made for it. The browser's own name stays as it is.
//!
//! It listens on the port QUIC has ([`wittyrelay_quic::shared`]), so there is no other port to open. It also tells whoever
//! asks from which address it sees them (STUN), which is how a browser learns what to tell a server behind a router.

mod cert;
mod drive;
mod pace;
mod pipe;
mod stun;

use std::{
    collections::{HashMap, HashSet},
    fmt, io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use futures::{
    FutureExt, StreamExt,
    channel::{mpsc as fmpsc, oneshot},
    future::BoxFuture,
    ready,
    stream::{FuturesUnordered, SelectAll},
};
use if_watch::{IfEvent, tokio::IfWatcher};
use libp2p_core::{
    Multiaddr,
    multiaddr::Protocol,
    muxing::{StreamMuxer, StreamMuxerEvent},
    transport::{DialOpts, ListenerId, TransportError, TransportEvent},
};
use libp2p_identity::{Keypair, PeerId};
use libp2p_webrtc_utils::{DropListener, Fingerprint, noise};
use str0m::config::DtlsCert;
use tokio::sync::mpsc;
use wittyrelay_quic::shared::{AsyncUdpSocket, Datagram, Shared, udp::Transmit};

use pipe::Meet;

/// How long a browser has from its first datagram until it has proven who it is.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// Connections at once, and those of them that haven't proven anything yet: in all, and from one address.
const AT_ONCE: usize = 1024;
const FROM_ONE: usize = 64;
const UNPROVEN: usize = 256;
const UNPROVEN_FROM_ONE: usize = 16;
/// Answers to "where am I seen from" in a second: in all, and to one address.
const TOLD_PER_SECOND: u32 = 2000;
const TOLD_TO_ONE: u32 = 5;

/// One stream of a browser's connection.
pub type Stream = libp2p_webrtc_utils::Stream<Pipe>;
pub use pipe::Pipe;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the connection is over")]
    Over,
    #[error("the browser took too long")]
    TooLong,
    #[error("the handshake failed: {0}")]
    Handshake(#[from] noise::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Listens for browsers on the ports of a QUIC transport made with
/// [`share_port`](wittyrelay_quic::Config::share_port).
pub struct Transport {
    keypair: Keypair,
    cert: DtlsCert,
    print: Fingerprint,
    shares: fmpsc::UnboundedReceiver<Shared>,
    /// Ports nobody listens on yet, and listeners whose port isn't open yet.
    spare: Vec<Shared>,
    waiting: Vec<(ListenerId, SocketAddr)>,
    listeners: SelectAll<Listener>,
    opener: Opener,
    waker: Option<Waker>,
}

impl Transport {
    pub fn new(
        keypair: &Keypair,
        shares: fmpsc::UnboundedReceiver<Shared>,
    ) -> Result<Self, String> {
        let cert = cert::of(keypair)?;
        Ok(Transport {
            keypair: keypair.clone(),
            print: Fingerprint::from_certificate(&cert.certificate),
            cert,
            shares,
            spare: Vec::new(),
            waiting: Vec::new(),
            listeners: SelectAll::new(),
            opener: Opener::default(),
            waker: None,
        })
    }

    /// Lets browsers in through this computer's own router.
    pub fn opener(&self) -> Opener {
        self.opener.clone()
    }

    fn pair_up(&mut self) {
        let mut i = 0;
        while i < self.waiting.len() {
            let (id, at) = self.waiting[i];
            let fits = |s: &Shared| {
                s.local.is_ipv4() == at.is_ipv4() && (at.port() == 0 || s.local.port() == at.port())
            };
            let Some(n) = self.spare.iter().position(fits) else {
                i += 1;
                continue;
            };
            self.waiting.remove(i);
            let shared = self.spare.remove(n);
            self.opener.lock().push(shared.socket.clone());
            self.listeners.push(Listener::new(id, shared, self));
        }
    }
}

/// What an address for browsers has to say besides where this node is: the hash of its certificate, as text.
/// [`address_for_browsers`] puts it there.
pub fn certhash(keypair: &Keypair) -> Result<String, String> {
    let print = Fingerprint::from_certificate(&cert::of(keypair)?.certificate);
    let text = Protocol::Certhash(print.to_multihash()).to_string();
    Ok(text.trim_start_matches("/certhash/").to_owned())
}

/// Where a browser reaches the node that QUIC reaches at this address. Its ID stays on the end.
pub fn address_for_browsers(quic: &Multiaddr, certhash: &str) -> Option<Multiaddr> {
    let hash = format!("/certhash/{certhash}").parse::<Multiaddr>().ok()?;
    let mut out = Multiaddr::empty();
    let mut is_quic = false;
    for part in quic {
        match part {
            Protocol::QuicV1 => {
                is_quic = true;
                out.push(Protocol::WebRTCDirect);
                hash.iter().for_each(|p| out.push(p));
            }
            Protocol::Dns(_) | Protocol::Dns4(_) | Protocol::Dns6(_) => return None,
            other => out.push(other),
        }
    }
    is_quic.then_some(out)
}

/// Sends the datagrams that open a router for a browser that is about to come.
#[derive(Clone, Default)]
pub struct Opener(Arc<Mutex<Vec<Arc<dyn AsyncUdpSocket>>>>);

impl fmt::Debug for Opener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Opener")
    }
}

impl Opener {
    fn lock(&self) -> MutexGuard<'_, Vec<Arc<dyn AsyncUdpSocket>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One datagram that says nothing to this address, from every port browsers come in at.
    pub async fn knock(&self, at: SocketAddr) {
        let sockets = self.lock().clone();
        let id = rand_id();
        let contents = stun::nothing(id);
        for socket in &sockets {
            if socket
                .local_addr()
                .is_ok_and(|a| a.is_ipv4() == at.is_ipv4())
            {
                let datagram = Transmit {
                    destination: at,
                    ecn: None,
                    contents: &contents,
                    segment_size: None,
                    src_ip: None,
                };
                drive::send(socket, &datagram).await;
            }
        }
    }
}

fn rand_id() -> [u8; 12] {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let (a, b) = (
        RandomState::new().build_hasher().finish(),
        RandomState::new().build_hasher().finish(),
    );
    let mut id = [0; 12];
    id[..8].copy_from_slice(&a.to_le_bytes());
    id[8..].copy_from_slice(&b.to_le_bytes()[..4]);
    id
}

impl libp2p_core::Transport for Transport {
    type Output = (PeerId, Connection);
    type Error = Error;
    type ListenerUpgrade = BoxFuture<'static, Result<Self::Output, Error>>;
    type Dial = BoxFuture<'static, Result<Self::Output, Error>>;

    fn listen_on(&mut self, id: ListenerId, addr: Multiaddr) -> Result<(), TransportError<Error>> {
        let at = listen_at(&addr).ok_or(TransportError::MultiaddrNotSupported(addr))?;
        self.waiting.push((id, at));
        if let Some(w) = self.waker.take() {
            w.wake();
        }
        Ok(())
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|(i, _)| *i != id);
        let listener = self.listeners.iter_mut().find(|l| l.id == id);
        listener.map(Listener::close).is_some() || self.waiting.len() != before
    }

    fn dial(&mut self, addr: Multiaddr, _: DialOpts) -> Result<Self::Dial, TransportError<Error>> {
        Err(TransportError::MultiaddrNotSupported(addr))
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        while let Poll::Ready(Some(shared)) = self.shares.poll_next_unpin(cx) {
            self.spare.push(shared);
        }
        self.pair_up();
        if let Poll::Ready(Some(event)) = self.listeners.poll_next_unpin(cx) {
            return Poll::Ready(event);
        }
        self.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

fn listen_at(addr: &Multiaddr) -> Option<SocketAddr> {
    let mut parts = addr.iter();
    let ip: IpAddr = match parts.next()? {
        Protocol::Ip4(ip) => ip.into(),
        Protocol::Ip6(ip) => ip.into(),
        _ => return None,
    };
    match (parts.next()?, parts.next()?, parts.next()) {
        (Protocol::Udp(port), Protocol::WebRTCDirect, None) => Some(SocketAddr::new(ip, port)),
        _ => None,
    }
}

fn address(at: SocketAddr, print: Option<Fingerprint>) -> Multiaddr {
    let addr = Multiaddr::empty()
        .with(at.ip().into())
        .with(Protocol::Udp(at.port()))
        .with(Protocol::WebRTCDirect);
    match print {
        Some(p) => addr.with(Protocol::Certhash(p.to_multihash())),
        None => addr,
    }
}

type Upgrade = BoxFuture<'static, Result<(PeerId, Connection), Error>>;

struct Listener {
    id: ListenerId,
    local: SocketAddr,
    print: Fingerprint,
    cards: Option<IfWatcher>,
    /// The address of a listener on one address, until it was told.
    told: Option<Multiaddr>,
    coming: mpsc::Receiver<(SocketAddr, Upgrade)>,
    door: Option<tokio::task::JoinHandle<()>>,
    waker: Option<Waker>,
}

impl Listener {
    fn new(id: ListenerId, shared: Shared, of: &Transport) -> Self {
        let (tx, coming) = mpsc::channel(32);
        let local = shared.local;
        let print = of.print;
        let door = Door {
            keypair: of.keypair.clone(),
            cert: of.cert.clone(),
            print,
            socket: shared.socket,
            local,
            book: Arc::default(),
            coming: tx,
            told: (Instant::now(), 0, HashMap::new()),
        };
        let one = !local.ip().is_unspecified();
        Listener {
            id,
            local,
            print,
            cards: if one { None } else { IfWatcher::new().ok() },
            told: one.then(|| address(local, Some(print))),
            coming,
            door: Some(tokio::spawn(door.run(shared.datagrams))),
            waker: None,
        }
    }

    fn close(&mut self) {
        if let Some(door) = self.door.take() {
            door.abort();
        }
        if let Some(w) = self.waker.take() {
            w.wake();
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.close();
    }
}

impl futures::Stream for Listener {
    type Item = TransportEvent<Upgrade, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let listener_id = self.id;
        if self.door.is_none() {
            return Poll::Ready(None);
        }
        if let Some(listen_addr) = self.told.take() {
            return Poll::Ready(Some(TransportEvent::NewAddress {
                listener_id,
                listen_addr,
            }));
        }
        let (local, print) = (self.local, self.print);
        while let Some(Poll::Ready(event)) = self.cards.as_mut().map(|c| c.poll_if_event(cx)) {
            let (net, up) = match event {
                Ok(IfEvent::Up(net)) => (net, true),
                Ok(IfEvent::Down(net)) => (net, false),
                Err(e) => {
                    let error = Error::Io(e);
                    return Poll::Ready(Some(TransportEvent::ListenerError { listener_id, error }));
                }
            };
            if net.addr().is_ipv4() != local.is_ipv4() {
                continue;
            }
            let listen_addr = address(SocketAddr::new(net.addr(), local.port()), Some(print));
            return Poll::Ready(Some(match up {
                true => TransportEvent::NewAddress {
                    listener_id,
                    listen_addr,
                },
                false => TransportEvent::AddressExpired {
                    listener_id,
                    listen_addr,
                },
            }));
        }
        if let Poll::Ready(Some((from, upgrade))) = self.coming.poll_recv(cx) {
            return Poll::Ready(Some(TransportEvent::Incoming {
                listener_id,
                upgrade,
                local_addr: address(local, Some(print)),
                send_back_addr: address(from, None),
            }));
        }
        self.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Which connection a datagram belongs to.
#[derive(Default)]
struct Book {
    by_name: HashMap<String, Entry>,
    by_place: HashMap<SocketAddr, String>,
}

struct Entry {
    to: mpsc::Sender<Datagram>,
    places: HashSet<SocketAddr>,
    from: IpAddr,
    since: Instant,
    /// Where its last datagram came from that wasn't a check.
    last: Option<SocketAddr>,
    proven: bool,
    meet: Arc<Meet>,
}

impl Book {
    /// Takes a connection out. Its addresses are free, but for those another one has by now.
    fn remove(&mut self, name: &str, meet: &Arc<Meet>) {
        if self
            .by_name
            .get(name)
            .is_none_or(|e| !Arc::ptr_eq(&e.meet, meet))
        {
            return;
        }
        if let Some(entry) = self.by_name.remove(name) {
            for place in &entry.places {
                if self.by_place.get(place).is_some_and(|n| n == name) {
                    self.by_place.remove(place);
                }
            }
        }
    }

    /// Makes room among those that have proven nothing: the one that got least far and is oldest goes.
    fn make_room(&mut self, from: Option<IpAddr>, most: usize) {
        let unproven = || {
            self.by_name
                .iter()
                .filter(|(_, e)| !e.proven && from.is_none_or(|ip| ip == e.from))
        };
        if unproven().count() < most {
            return;
        }
        let oldest = unproven().min_by_key(|(_, e)| (e.last.is_some(), e.since));
        if let Some((name, meet)) = oldest.map(|(n, e)| (n.clone(), e.meet.clone())) {
            self.remove(&name, &meet);
            meet.end();
            meet.call.notify_one();
        }
    }

    /// Whether this address may be this connection's: it is nobody's, or whose it is has proven nothing.
    fn free(&self, place: &SocketAddr, name: &str) -> bool {
        self.by_place
            .get(place)
            .and_then(|n| self.by_name.get(n).filter(|_| n != name))
            .is_none_or(|e| !e.proven)
    }
}

/// A household: an IPv4 address, or an IPv6 network of 64 bits.
fn household(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => std::net::Ipv6Addr::from(u128::from(ip) >> 64 << 64).into(),
        v4 => v4,
    }
}

type SharedBook = Arc<Mutex<Book>>;

fn open(book: &SharedBook) -> MutexGuard<'_, Book> {
    book.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hands every datagram to its connection, and starts new ones.
struct Door {
    keypair: Keypair,
    cert: DtlsCert,
    print: Fingerprint,
    socket: Arc<dyn AsyncUdpSocket>,
    local: SocketAddr,
    book: SharedBook,
    coming: mpsc::Sender<(SocketAddr, Upgrade)>,
    told: (Instant, u32, HashMap<IpAddr, u32>),
}

impl Door {
    async fn run(mut self, mut datagrams: fmpsc::Receiver<Datagram>) {
        while let Some(d) = datagrams.next().await {
            match d.data.first() {
                Some(0..=3) => match stun::read(&d.data) {
                    Some(stun::Asks::Where(id)) => self.tell(id, &d).await,
                    Some(stun::Asks::In(name, theirs)) => {
                        let (name, theirs) = (name.to_owned(), theirs.to_owned());
                        self.check(name, theirs, d);
                    }
                    None => {}
                },
                _ => {
                    let mut book = open(&self.book);
                    let Book { by_name, by_place } = &mut *book;
                    if let Some(e) = by_place.get(&d.from).and_then(|n| by_name.get_mut(n)) {
                        // One that is proven stays at the address it proved itself from.
                        if !e.proven {
                            e.last = Some(d.from);
                        } else if e.last != Some(d.from) {
                            continue;
                        }
                        let _ = e.to.try_send(d);
                    }
                }
            }
        }
    }

    async fn tell(&mut self, id: [u8; 12], d: &Datagram) {
        if self.told.0.elapsed() >= Duration::from_secs(1) {
            self.told = (Instant::now(), 0, HashMap::new());
        }
        if self.told.1 >= TOLD_PER_SECOND {
            return;
        }
        let one = self.told.2.entry(household(d.from.ip())).or_default();
        if *one >= TOLD_TO_ONE {
            return;
        }
        *one += 1;
        self.told.1 += 1;
        let contents = stun::seen_from(id, d.from);
        let src_ip = d.to.filter(|_| self.local.ip().is_unspecified());
        let answer = Transmit {
            destination: d.from,
            ecn: None,
            contents: &contents,
            segment_size: None,
            src_ip,
        };
        let _ = self.socket.try_send(&answer);
    }

    /// A browser's check, of a connection that is known or of a new one.
    fn check(&self, name: String, theirs: String, d: Datagram) {
        if !stun::signed_with(&d.data, &name) {
            return;
        }
        let mut book = open(&self.book);
        if !book.free(&d.from, &name) {
            return;
        }
        let from = d.from;
        if let Some(entry) = book.by_name.get_mut(&name) {
            // A proven one stays where it is: whoever knows its name could else have its films sent to somebody.
            let known = entry.places.contains(&from);
            if (entry.proven && entry.last != Some(from)) || (!known && entry.places.len() >= 16) {
                return;
            }
            entry.places.insert(from);
            let _ = entry.to.try_send(d);
            book.by_place.insert(from, name);
            return;
        }
        let home = household(from.ip());
        book.make_room(Some(home), UNPROVEN_FROM_ONE);
        book.make_room(None, UNPROVEN);
        if book.by_name.len() >= AT_ONCE
            || book.by_name.values().filter(|e| e.from == home).count() >= FROM_ONE
        {
            return;
        }
        let Ok(place) = self.coming.try_reserve() else {
            return;
        };
        let (to, datagrams) = mpsc::channel(512);
        let _ = to.try_send(d);
        let meet = Arc::new(Meet::default());
        book.by_place.insert(from, name.clone());
        book.by_name.insert(
            name.clone(),
            Entry {
                to,
                places: [from].into(),
                from: home,
                since: Instant::now(),
                last: None,
                proven: false,
                meet: meet.clone(),
            },
        );
        drop(book);
        let (ready, first) = oneshot::channel();
        let (opened, streams) = mpsc::channel(64);
        let start = drive::Start {
            name: name.clone(),
            theirs,
            cert: self.cert.clone(),
            socket: self.socket.clone(),
            local: self.local,
            datagrams,
            meet: meet.clone(),
            ready,
            opened,
        };
        let connection = Connection {
            meet,
            streams,
            wanted: None,
            dropped: FuturesUnordered::new(),
            waker: None,
        };
        let (book, gone, its) = (self.book.clone(), name.clone(), start.meet.clone());
        tokio::spawn(async move {
            drive::run(start).await;
            open(&book).remove(&gone, &its);
        });
        let (keypair, print, book) = (self.keypair.clone(), self.print, self.book.clone());
        let upgrade = async move {
            let prove = async {
                let (pipe, theirs) = first.await.map_err(|_| Error::Over)?;
                let (stream, left) = libp2p_webrtc_utils::Stream::new(pipe);
                drop(left);
                Ok::<_, Error>(noise::inbound(keypair, stream, theirs, print).await?)
            };
            // Dropping the connection ends its task.
            let peer = tokio::time::timeout(HANDSHAKE, prove)
                .await
                .map_err(|_| Error::TooLong)??;
            if let Some(entry) = open(&book).by_name.get_mut(&name) {
                entry.proven = true;
                entry.meet.lock().proven = true;
            }
            Ok((peer, connection))
        };
        place.send((from, upgrade.boxed()));
    }
}

/// A browser's connection. Every stream is a data channel.
pub struct Connection {
    meet: Arc<Meet>,
    streams: mpsc::Receiver<Pipe>,
    wanted: Option<oneshot::Receiver<Pipe>>,
    /// Streams that were dropped before they were closed tell the browser so.
    dropped: FuturesUnordered<DropListener<Pipe>>,
    waker: Option<Waker>,
}

impl Connection {
    fn stream(&mut self, pipe: Pipe) -> Stream {
        let (stream, left) = libp2p_webrtc_utils::Stream::new(pipe);
        self.dropped.push(left);
        if let Some(w) = self.waker.take() {
            w.wake();
        }
        stream
    }

    fn end(&self) {
        self.meet.end();
        self.meet.call.notify_one();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.end();
    }
}

impl StreamMuxer for Connection {
    type Substream = Stream;
    type Error = Error;

    fn poll_inbound(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Stream, Error>> {
        match ready!(self.streams.poll_recv(cx)) {
            Some(pipe) => Poll::Ready(Ok(self.stream(pipe))),
            None => Poll::Ready(Err(Error::Over)),
        }
    }

    fn poll_outbound(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Stream, Error>> {
        if self.wanted.is_none() {
            let (tx, rx) = oneshot::channel();
            let mut all = self.meet.lock();
            if all.over {
                return Poll::Ready(Err(Error::Over));
            }
            all.wanted.push(tx);
            drop(all);
            self.meet.call.notify_one();
            self.wanted = Some(rx);
        }
        let Some(wanted) = self.wanted.as_mut() else {
            return Poll::Pending;
        };
        let got = ready!(wanted.poll_unpin(cx));
        self.wanted = None;
        Poll::Ready(got.map(|pipe| self.stream(pipe)).map_err(|_| Error::Over))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.end();
        Poll::Ready(Ok(()))
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<StreamMuxerEvent, Error>> {
        while let Poll::Ready(Some(_)) = self.dropped.poll_next_unpin(cx) {}
        self.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! libp2p's WebRTC Direct from a browser. The answering end is `web-transport`, which says how it differs from libp2p's
//! own: nothing the browser made is changed.

use std::{
    cell::RefCell,
    net::SocketAddr,
    pin::Pin,
    rc::{Rc, Weak},
    task::{Context, Poll, Waker, ready},
    time::Duration,
};

use futures::{
    AsyncRead, AsyncWrite, FutureExt, StreamExt,
    channel::mpsc,
    future::{Either, LocalBoxFuture, select},
    stream::FuturesUnordered,
};
use futures_timer::Delay;
use js_sys::{Array, Object, Reflect};
use libp2p::{
    Multiaddr, PeerId,
    core::{
        muxing::{StreamMuxer, StreamMuxerBox, StreamMuxerEvent},
        transport::{Boxed, DialOpts, ListenerId, Transport as _, TransportError, TransportEvent},
    },
    identity::Keypair,
};
use libp2p_webrtc_utils::{DropListener, Fingerprint, noise};
use rand::{RngExt as _, distr::Alphanumeric};
use send_wrapper::SendWrapper;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    RtcConfiguration, RtcDataChannel, RtcDataChannelEvent, RtcDataChannelInit, RtcDataChannelType,
    RtcIceServer, RtcPeerConnection, RtcPeerConnectionIceEvent, RtcSdpType,
    RtcSessionDescriptionInit, RtcSignalingState,
};

use crate::channel::{Ending, PollDataChannel};

/// How long one try takes at most: through a router that has to be opened first it takes a few seconds.
const CONNECT: Duration = Duration::from_secs(12);
/// How long the browser gets to learn its own address.
const LOOK: Duration = Duration::from_secs(3);
/// How long it waits for its address on the other internet, IPv4 or IPv6, once one is known.
const OTHER: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<JsValue> for Error {
    fn from(v: JsValue) -> Self {
        let text = v
            .dyn_ref::<js_sys::Error>()
            .map(|e| String::from(e.message()));
        Error(text.unwrap_or_else(|| "the browser refused".into()))
    }
}

type Shut = Closure<dyn FnMut(RtcDataChannelEvent)>;

/// A connection the browser has made ready, before it knows whom it is to.
pub struct Ready {
    pc: Rc<Pc>,
    first: RtcDataChannel,
    /// Where the browser is seen from outside, as the STUN server it asked says.
    pub seen: Vec<SocketAddr>,
}

/// Closes the browser's connection with the last who uses it. It knows who waits for one of its channels.
struct Pc(RtcPeerConnection, RefCell<Vec<Weak<Ending>>>);

impl Pc {
    fn channel(&self, inner: RtcDataChannel) -> PollDataChannel {
        let channel = PollDataChannel::new(inner);
        let mut all = self.1.borrow_mut();
        all.retain(|w| w.strong_count() > 0);
        all.push(Rc::downgrade(channel.ending()));
        channel
    }

    /// Closing from this side ends every channel, and browsers fire no event for it: whoever reads one is told here,
    /// or a film that was loading would wait for ever.
    fn close(&self) {
        self.0.close();
        let all = self.1.take();
        for ending in all.iter().filter_map(Weak::upgrade) {
            ending.end();
        }
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        self.0.set_ondatachannel(None);
        self.0.set_onconnectionstatechange(None);
        self.0.set_onicecandidate(None);
        self.close();
    }
}

/// Makes one ready. `ask` is who is asked where the browser is seen from; nobody, when that isn't needed.
pub async fn prepare(ask: &[SocketAddr]) -> Result<Ready, Error> {
    let config = RtcConfiguration::new();
    let servers = Array::new();
    for at in ask {
        let server = RtcIceServer::new();
        server.set_urls(&format!("stun:{at}").into());
        servers.push(&server);
    }
    config.set_ice_servers(&servers);
    let pc = Rc::new(Pc(
        RtcPeerConnection::new_with_configuration(&config)?,
        RefCell::default(),
    ));
    let options = RtcDataChannelInit::new();
    options.set_negotiated(true);
    options.set_id(0);
    let first =
        pc.0.create_data_channel_with_data_channel_dict("", &options);
    first.set_binary_type(RtcDataChannelType::Arraybuffer);

    let (tx, mut found) = mpsc::unbounded();
    let tell = Closure::<dyn FnMut(_)>::new(move |e: RtcPeerConnectionIceEvent| {
        let _ = tx.unbounded_send(e.candidate().map(|c| c.candidate()));
    });
    if !ask.is_empty() {
        pc.0.set_onicecandidate(Some(tell.as_ref().unchecked_ref()));
    }
    let offer = JsFuture::from(pc.0.create_offer()).await?;
    JsFuture::from(pc.0.set_local_description(&offer.unchecked_into())).await?;
    let mut seen = Vec::new();
    if !ask.is_empty() {
        let mut enough = Delay::new(LOOK);
        while let Either::Left((Some(Some(line)), _)) = select(found.next(), &mut enough).await {
            if let Some(at) = outside(&line).filter(|at| !seen.contains(at)) {
                seen.push(at);
                // The rest are its own addresses at home, which take longer and help nobody; only one of the other
                // kind of internet may still come.
                enough = Delay::new(OTHER);
            }
        }
        pc.0.set_onicecandidate(None);
    }
    Ok(Ready { pc, first, seen })
}

/// The address in a candidate's line, if it is one as seen from outside.
fn outside(line: &str) -> Option<SocketAddr> {
    let words: Vec<&str> = line.split(' ').collect();
    let kind = words.iter().position(|w| *w == "typ")?;
    if !words.get(2)?.eq_ignore_ascii_case("udp") || words.get(kind + 1)? != &"srflx" {
        return None;
    }
    Some(SocketAddr::new(
        words.get(4)?.parse().ok()?,
        words.get(5)?.parse().ok()?,
    ))
}

/// What the other end would have answered: all of it is known from its address.
fn answer(to: &[SocketAddr], print: Fingerprint, name: &str) -> String {
    let mut sdp = format!(
        "v=0\r\no=- 0 0 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=ice-lite\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
         c=IN IP4 0.0.0.0\r\na=mid:0\r\na=ice-options:ice2\r\na=ice-ufrag:{name}\r\na=ice-pwd:{name}\r\n\
         a=fingerprint:sha-256 {}\r\na=setup:passive\r\na=sctp-port:5000\r\na=max-message-size:16384\r\n",
        print.to_sdp_format()
    );
    for (i, at) in to.iter().enumerate() {
        let order = 2_130_706_431 - i as u32;
        sdp += &format!(
            "a=candidate:{} 1 UDP {order} {} {} typ host\r\n",
            i + 1,
            at.ip(),
            at.port()
        );
    }
    sdp + "a=end-of-candidates\r\n"
}

/// Connects to the first of these addresses that answers, and learns who is there.
async fn connect(
    ready: Ready,
    to: &[SocketAddr],
    print: Fingerprint,
    key: &Keypair,
) -> Result<(PeerId, Connection), Error> {
    let Ready { pc, first, .. } = ready;
    let name: String = rand::rng()
        .sample_iter(&Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();
    let (connection, first) = Connection::new(pc.clone(), first);
    let description = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
    description.set_sdp(&answer(to, print, &name));
    JsFuture::from(pc.0.set_remote_description(&description)).await?;
    let mine =
        pc.0.local_description()
            .map(|d| d.sdp())
            .unwrap_or_default();
    let mine =
        fingerprint(&mine).ok_or_else(|| Error("the browser named no certificate".into()))?;
    let prove = std::pin::pin!(noise::outbound(key.clone(), first, print, mine));
    match select(prove, Delay::new(CONNECT)).await {
        Either::Left((who, _)) => Ok((who.map_err(|e| Error(e.to_string()))?, connection)),
        Either::Right(_) => Err(Error("no answer".into())),
    }
}

fn fingerprint(sdp: &str) -> Option<Fingerprint> {
    let line = sdp
        .lines()
        .find_map(|l| l.strip_prefix("a=fingerprint:sha-256 "))?;
    Some(Fingerprint::raw(
        hex::decode(line.trim().replace(':', ""))
            .ok()?
            .try_into()
            .ok()?,
    ))
}

/// A connection that was made ready beforehand, for the next dial to one address.
#[derive(Clone, Default)]
pub struct Prepared(Rc<RefCell<Option<Held>>>);

/// The address it is asked for by, all of them, and what was made ready.
type Held = (SocketAddr, Vec<SocketAddr>, Ready);

impl Prepared {
    /// Dialling the first of these addresses uses this one, and tries all of them at once.
    pub fn put(&self, to: Vec<SocketAddr>, ready: Ready) {
        if let Some(first) = to.first() {
            *self.0.borrow_mut() = Some((*first, to, ready));
        }
    }

    fn held(&self, at: SocketAddr) -> Option<(Vec<SocketAddr>, Ready)> {
        let mut held = self.0.borrow_mut();
        held.as_ref()
            .is_some_and(|(first, ..)| *first == at)
            .then(|| held.take())
            .flatten()
            .map(|(_, to, r)| (to, r))
    }
}

pub struct Transport {
    key: Keypair,
    prepared: SendWrapper<Prepared>,
}

impl Transport {
    pub fn boxed(key: &Keypair, prepared: Prepared) -> Boxed<(PeerId, StreamMuxerBox)> {
        Transport {
            key: key.clone(),
            prepared: SendWrapper::new(prepared),
        }
        .map(|(peer, connection), _| (peer, StreamMuxerBox::new(connection)))
        .boxed()
    }
}

type Dialling = SendWrapper<LocalBoxFuture<'static, Result<(PeerId, Connection), Error>>>;

impl libp2p::core::Transport for Transport {
    type Output = (PeerId, Connection);
    type Error = Error;
    type ListenerUpgrade = Dialling;
    type Dial = Dialling;

    fn listen_on(&mut self, _: ListenerId, addr: Multiaddr) -> Result<(), TransportError<Error>> {
        Err(TransportError::MultiaddrNotSupported(addr))
    }

    fn remove_listener(&mut self, _: ListenerId) -> bool {
        false
    }

    fn dial(&mut self, addr: Multiaddr, opts: DialOpts) -> Result<Dialling, TransportError<Error>> {
        let target = libp2p_webrtc_utils::parse_webrtc_dial_addr(&addr);
        let Some((at, print)) = target.filter(|(at, _)| !opts.role.is_listener() && at.port() != 0)
        else {
            return Err(TransportError::MultiaddrNotSupported(addr));
        };
        let (key, prepared) = (self.key.clone(), self.prepared.clone());
        let dial = async move {
            let (to, ready) = match prepared.held(at) {
                Some(p) => p,
                None => (vec![at], prepare(&[]).await?),
            };
            connect(ready, &to, print, &key).await
        };
        Ok(SendWrapper::new(dial.boxed_local()))
    }

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransportEvent<Dialling, Error>> {
        Poll::Pending
    }
}

pub struct Stream(SendWrapper<libp2p_webrtc_utils::Stream<PollDataChannel>>);

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_close(cx)
    }
}

/// Channels open at once, before no more are taken from the server.
const CHANNELS: usize = 256;

/// Every stream is a data channel.
pub struct Connection(SendWrapper<Inner>);

struct Inner {
    pc: Rc<Pc>,
    came: mpsc::UnboundedReceiver<Option<RtcDataChannel>>,
    left: FuturesUnordered<DropListener<PollDataChannel>>,
    waker: Option<Waker>,
    _on_channel: Shut,
    _on_state: Closure<dyn FnMut()>,
}

impl Connection {
    fn new(pc: Rc<Pc>, first: RtcDataChannel) -> (Self, Stream) {
        let (tx, came) = mpsc::unbounded();
        let gone = tx.clone();
        let on_channel = Shut::new(move |e: RtcDataChannelEvent| {
            let _ = tx.unbounded_send(Some(e.channel()));
        });
        pc.0.set_ondatachannel(Some(on_channel.as_ref().unchecked_ref()));
        let weak = Rc::downgrade(&pc);
        let on_state = Closure::<dyn FnMut()>::new(move || {
            let state = weak.upgrade().and_then(|pc| {
                Reflect::get(pc.0.unchecked_ref::<Object>(), &"connectionState".into()).ok()
            });
            if state
                .and_then(|s| s.as_string())
                .is_none_or(|s| s == "failed" || s == "closed")
            {
                let _ = gone.unbounded_send(None);
            }
        });
        pc.0.set_onconnectionstatechange(Some(on_state.as_ref().unchecked_ref()));
        let (stream, _) = libp2p_webrtc_utils::Stream::new(pc.channel(first));
        let inner = Inner {
            pc,
            came,
            left: FuturesUnordered::new(),
            waker: None,
            _on_channel: on_channel,
            _on_state: on_state,
        };
        (
            Connection(SendWrapper::new(inner)),
            Stream(SendWrapper::new(stream)),
        )
    }

    fn stream(&mut self, channel: RtcDataChannel) -> Stream {
        channel.set_binary_type(RtcDataChannelType::Arraybuffer);
        let (stream, left) = libp2p_webrtc_utils::Stream::new(self.0.pc.channel(channel));
        self.0.left.push(left);
        if let Some(w) = self.0.waker.take() {
            w.wake();
        }
        Stream(SendWrapper::new(stream))
    }
}

impl StreamMuxer for Connection {
    type Substream = Stream;
    type Error = Error;

    fn poll_inbound(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Stream, Error>> {
        match ready!(self.0.came.poll_next_unpin(cx)).flatten() {
            // A server asks a page for little: its identity, and whether it is still there.
            Some(channel) if self.0.left.len() >= CHANNELS => {
                channel.close();
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Some(channel) => Poll::Ready(Ok(self.stream(channel))),
            None => Poll::Ready(Err(Error("the connection broke off".into()))),
        }
    }

    fn poll_outbound(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<Stream, Error>> {
        // A closed one would throw.
        if self.0.pc.0.signaling_state() == RtcSignalingState::Closed {
            return Poll::Ready(Err(Error("the connection is closed".into())));
        }
        let channel = self.0.pc.0.create_data_channel("");
        Poll::Ready(Ok(self.stream(channel)))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.pc.close();
        Poll::Ready(Ok(()))
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<StreamMuxerEvent, Error>> {
        while let Poll::Ready(Some(_)) = self.0.left.poll_next_unpin(cx) {}
        self.0.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

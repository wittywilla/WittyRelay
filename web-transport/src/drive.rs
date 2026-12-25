// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! One browser's connection: str0m does the WebRTC, this feeds it.

use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use futures::{channel::oneshot, future::poll_fn};
use libp2p_webrtc_utils::Fingerprint;
use str0m::{
    Candidate, Event, Input, Output, Rtc,
    channel::{ChannelConfig, ChannelId},
    config::DtlsCert,
    ice::IceCreds,
    net::{Protocol, Receive},
};
use tokio::sync::mpsc;
use wittyrelay_quic::shared::{AsyncUdpSocket, Datagram, udp::Transmit};

use crate::{
    pace::Pace,
    pipe::{EACH, Meet, Pipe},
};

/// A browser says something every few seconds; one that was silent for this long is gone.
const SILENT: Duration = Duration::from_secs(25);
/// Written and not yet confirmed, for the whole connection: more than [`Pace`] ever allows.
const IN_FLIGHT: usize = 5 * 1024 * 1024;
/// With this much waiting to be read here, what else comes in is lost, and the browser slows down.
const UNREAD: usize = 2 * 1024 * 1024;
/// Channels a browser may have open at once.
const CHANNELS: usize = 512;
/// The same for one that hasn't proven who it is.
const UNREAD_UNPROVEN: usize = 64 * 1024;
const CHANNELS_UNPROVEN: usize = 8;

pub(crate) struct Start {
    /// What the browser calls this end, also its password, and what it calls itself.
    pub(crate) name: String,
    pub(crate) theirs: String,
    pub(crate) cert: DtlsCert,
    pub(crate) socket: Arc<dyn AsyncUdpSocket>,
    pub(crate) local: SocketAddr,
    pub(crate) datagrams: mpsc::Receiver<Datagram>,
    pub(crate) meet: Arc<Meet>,
    /// The first channel, for the handshake, and the certificate the browser really used.
    pub(crate) ready: oneshot::Sender<(Pipe, Fingerprint)>,
    pub(crate) opened: mpsc::Sender<Pipe>,
}

struct Drive {
    rtc: Rtc,
    socket: Arc<dyn AsyncUdpSocket>,
    local: SocketAddr,
    /// The addresses of this computer the browser wrote to.
    places: HashSet<SocketAddr>,
    meet: Arc<Meet>,
    first: ChannelId,
    ready: Option<oneshot::Sender<(Pipe, Fingerprint)>>,
    opened: mpsc::Sender<Pipe>,
    /// What came from each address and went to it, until the browser was heard to answer.
    paid: HashMap<SocketAddr, (usize, usize)>,
    pace: Pace,
    /// Counts what was written.
    turn: u64,
    /// Channels that had something under way at the last look.
    unsettled: HashSet<ChannelId>,
}

pub(crate) async fn run(start: Start) {
    let meet = start.meet.clone();
    if let Err(e) = talk(start).await {
        tracing::debug!("a browser's connection ended: {e}");
    }
    meet.end();
}

async fn talk(start: Start) -> Result<(), String> {
    let Start {
        name,
        theirs,
        cert,
        socket,
        local,
        mut datagrams,
        meet,
        ready,
        opened,
    } = start;
    let ours = IceCreds {
        ufrag: name.clone(),
        pass: name,
    };
    // Its password would only be needed to ask it something, which an end that only answers never does.
    let theirs = IceCreds {
        ufrag: theirs,
        pass: "unknown".into(),
    };
    let mut rtc = Rtc::builder()
        .set_ice_lite(true)
        .set_local_ice_credentials(ours)
        .set_dtls_cert(cert)
        // Nobody can say beforehand which certificate the browser uses. The handshake on the first channel proves both.
        .set_fingerprint_verification(false)
        .set_sctp_max_buffered_amount(IN_FLIGHT)
        .set_sctp_max_message_size(libp2p_webrtc_utils::MAX_MSG_LEN as u32)
        .build(Instant::now());
    let mut api = rtc.direct_api();
    api.set_remote_ice_credentials(theirs);
    api.set_ice_controlling(false);
    api.set_remote_fingerprint(
        "sha-256 00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00"
            .parse()
            .map_err(|_| "no fingerprint")?,
    );
    api.start_dtls(false).map_err(|e| e.to_string())?;
    api.start_sctp(false);
    let first = api.create_data_channel(ChannelConfig {
        negotiated: Some(0),
        ..ChannelConfig::default()
    });
    let mut drive = Drive {
        rtc,
        socket,
        local,
        places: HashSet::new(),
        meet,
        first,
        ready: Some(ready),
        opened,
        paid: HashMap::new(),
        pace: Pace::new(Instant::now()),
        turn: 0,
        unsettled: HashSet::new(),
    };
    let mut heard = Instant::now();
    loop {
        let next = drive.turn().await?;
        let next = next.min(heard + SILENT);
        tokio::select! {
            came = datagrams.recv() => {
                let Some(d) = came else { return Ok(()) };
                heard = Instant::now();
                drive.take(heard, d)?;
                // Whatever else is already there, before the next round of writing.
                for _ in 0..64 {
                    match datagrams.try_recv() {
                        Ok(d) => {
                            drive.settle().await?;
                            drive.take(heard, d)?;
                        }
                        Err(_) => break,
                    }
                }
            }
            _ = drive.meet.call.notified() => {
                if drive.meet.lock().over {
                    let _ = drive.rtc.close();
                    let _ = drive.settle().await;
                    return Ok(());
                }
            }
            _ = tokio::time::sleep_until(next.into()) => {
                let now = Instant::now();
                if now >= heard + SILENT {
                    return Err("nothing heard any more".into());
                }
                drive.rtc.handle_input(Input::Timeout(now)).map_err(|e| e.to_string())?;
            }
        }
    }
}

impl Drive {
    fn take(&mut self, now: Instant, d: Datagram) -> Result<(), String> {
        // STUN keeps the connection alive; anything else waits its turn, and is sent again when it is lost.
        if d.data.first().is_some_and(|b| *b >= 20) {
            let all = self.meet.lock();
            let most = if all.proven { UNREAD } else { UNREAD_UNPROVEN };
            if all.unread > most {
                return Ok(());
            }
        }
        if self.ready.is_some() {
            self.paid.entry(d.from).or_default().0 += d.data.len();
        }
        let ip =
            d.to.filter(|ip| !ip.is_unspecified())
                .unwrap_or_else(|| match self.local.ip() {
                    ip if !ip.is_unspecified() => ip,
                    IpAddr::V4(_) => [127, 0, 0, 1].into(),
                    IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
                });
        let destination = SocketAddr::new(ip, self.local.port());
        if !self.places.contains(&destination) {
            if self.places.len() >= 16 {
                return Ok(());
            }
            let place = Candidate::host(destination, "udp").map_err(|e| e.to_string())?;
            self.rtc.add_local_candidate(place);
            self.places.insert(destination);
        }
        let Ok(contents) = d.data.as_slice().try_into() else {
            return Ok(());
        };
        let input = Input::Receive(
            now,
            Receive {
                proto: Protocol::Udp,
                source: d.from,
                destination,
                contents,
            },
        );
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Everything there is to do now. Returns when to look again.
    async fn turn(&mut self) -> Result<Instant, String> {
        loop {
            let next = self.settle().await?;
            if !self.write()? {
                return Ok(next);
            }
        }
    }

    /// Sends what str0m has to send and hands on what it has to say, until it wants nothing more.
    async fn settle(&mut self) -> Result<Instant, String> {
        loop {
            match self.rtc.poll_output().map_err(|e| e.to_string())? {
                Output::Timeout(at) if self.rtc.is_alive() => return Ok(at),
                Output::Timeout(_) => return Err("closed".into()),
                Output::Transmit(t) => {
                    // Nobody has shown yet that they are at this address: they get little more than they sent (as in QUIC).
                    if self.ready.is_some() {
                        let (came, went) = self.paid.entry(t.destination).or_default();
                        if *went + t.contents.len() > *came * 3 {
                            continue;
                        }
                        *went += t.contents.len();
                    }
                    let known = self.places.contains(&t.source);
                    let datagram = Transmit {
                        destination: t.destination,
                        ecn: None,
                        contents: &t.contents,
                        segment_size: None,
                        src_ip: (known && self.local.ip().is_unspecified()).then(|| t.source.ip()),
                    };
                    send(&self.socket, &datagram).await;
                }
                Output::Event(e) => self.happened(e)?,
            }
        }
    }

    fn happened(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::ChannelOpen(id, _) if id == self.first => {
                let print = self
                    .rtc
                    .direct_api()
                    .remote_dtls_fingerprint()
                    .map(|f| f.bytes.clone());
                let print: [u8; 32] = print
                    .and_then(|b| b.try_into().ok())
                    .ok_or("no certificate")?;
                if let Some(ready) = self.ready.take() {
                    let _ = ready.send((self.meet.pipe(id), Fingerprint::raw(print)));
                }
            }
            Event::ChannelOpen(id, _) if !self.meet.lock().lanes.contains_key(&id) => {
                let (open, proven) = {
                    let all = self.meet.lock();
                    (all.lanes.len(), all.proven)
                };
                let most = if proven { CHANNELS } else { CHANNELS_UNPROVEN };
                if open >= most || self.opened.try_send(self.meet.pipe(id)).is_err() {
                    self.rtc.direct_api().close_data_channel(id);
                }
            }
            Event::ChannelData(data) => {
                let mut all = self.meet.lock();
                let mut n = 0;
                if let Some(lane) = all.lanes.get_mut(&data.id).filter(|l| !l.left) {
                    n = data.data.len() + EACH;
                    lane.came.push_back(data.data.into());
                    lane.wake_reader();
                }
                all.unread += n;
            }
            Event::ChannelClose(id) => {
                if let Some(lane) = self.meet.lock().lanes.get_mut(&id) {
                    lane.end();
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Hands str0m what the streams wrote, a message from each in turn, for as long as it takes any.
    fn write(&mut self) -> Result<bool, String> {
        let meet = self.meet.clone();
        let mut all = meet.lock();
        let mut wrote = false;
        for want in std::mem::take(&mut all.wanted) {
            let id = self
                .rtc
                .direct_api()
                .create_data_channel(ChannelConfig::default());
            all.lanes.entry(id).or_default();
            drop(all);
            // Dropped by who asked for it: the pipe says so itself.
            let _ = want.send(meet.pipe(id));
            all = meet.lock();
            wrote = true;
        }
        let now = Instant::now();
        let mut under_way = 0;
        let mut unsettled = std::mem::take(&mut self.unsettled);
        for id in all.lanes.iter().filter(|(_, l)| !l.gone).map(|(id, _)| *id) {
            if let Some(mut channel) = self.rtc.channel(id) {
                let n = channel.buffered_amount();
                under_way += n;
                unsettled.remove(&id);
                if n > 0 {
                    self.unsettled.insert(id);
                }
            }
        }
        // What a closed channel still had under way was given up, not confirmed.
        if unsettled.is_empty() {
            self.pace.heard(under_way, now);
        } else {
            self.pace.forget(under_way, now);
        }
        let most = self.pace.most();
        let mut full = under_way >= most;
        let dry = !full;
        // Each in turn, the one that waited longest first: none waits for another's film.
        let mut order: Vec<ChannelId> = all
            .lanes
            .iter()
            .filter(|(_, l)| !l.gone && !l.going.is_empty())
            .map(|(id, _)| *id)
            .collect();
        order.sort_by_key(|id| all.lanes.get(id).map(|l| l.turn));
        while !full && !order.is_empty() {
            let mut left = Vec::with_capacity(order.len());
            for id in order {
                let Some(lane) = all.lanes.get_mut(&id).filter(|_| !full) else {
                    continue;
                };
                let (Some(next), Some(mut channel)) = (lane.going.front(), self.rtc.channel(id))
                else {
                    continue;
                };
                let n = next.len();
                if !channel.write(true, next).map_err(|e| e.to_string())? {
                    full = true;
                    continue;
                }
                lane.sent();
                self.unsettled.insert(id);
                self.turn += 1;
                lane.turn = self.turn;
                self.pace.wrote(n, now);
                under_way += n;
                full = under_way >= most;
                wrote = true;
                left.push(id);
            }
            order = left;
        }
        self.pace.ran_dry(dry && !full);
        let done: Vec<ChannelId> = all
            .lanes
            .iter()
            .filter(|(_, l)| l.left && (l.gone || l.going.is_empty()))
            .map(|(id, _)| *id)
            .collect();
        for id in done {
            if let Some(lane) = all.lanes.remove(&id) {
                all.unread -= lane.came.iter().map(|b| b.len() + EACH).sum::<usize>();
                if !lane.gone {
                    self.rtc.direct_api().close_data_channel(id);
                }
                wrote = true;
            }
        }
        Ok(wrote)
    }
}

/// Sends a datagram, waiting while the system has no room. One it refuses is lost like any other.
pub(crate) async fn send(socket: &Arc<dyn AsyncUdpSocket>, datagram: &Transmit<'_>) {
    while let Err(e) = socket.try_send(datagram) {
        if e.kind() != io::ErrorKind::WouldBlock {
            return;
        }
        let mut room = socket.clone().create_io_poller();
        if poll_fn(|cx| room.as_mut().poll_writable(cx)).await.is_err() {
            return;
        }
    }
}

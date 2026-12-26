// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Tries connections between a device and a server at home over simulated networks of every kind, with the real
//! programs, on one Linux computer: `testbed/run`. Each row is an internet of its own, with the kernel's own routers;
//! a film is played through it, and where the row says so something goes wrong in the middle.
//!
//! Not simulated: a real provider's oddities. A row that works here is not proof for real networks; one that doesn't
//! work here won't work there either.

mod page;
mod television;
mod world;

use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use wittyrelay_code::{RelayCode, key_of, relay_of};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpSocket},
    process::{Child, ChildStdin, Command},
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};
use world::{Gate, Line, Shows, World, socket_in};

/// A kind of network.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Net {
    /// A public address of its own.
    Open,
    /// A usual router at home: the same port for everyone, only those spoken to may answer.
    Home,
    /// The same, and it opens ports when asked.
    HomeOpens,
    /// A strict router: another port for each address.
    Strict,
    /// Behind a usual router behind the provider's own.
    Carrier,
    /// The provider's router is a strict one, as on many mobile networks.
    Mobile,
    /// No UDP.
    NoUdp,
    /// Only TCP to 443, and only what looks like TLS.
    Only443,
    /// Only IPv6, let in only as an answer.
    OnlyV6,
    /// A bad line: 80 ms, 2% lost, 12 Mbit/s.
    Bad,
}

/// What goes wrong in the middle of the film.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Then {
    Nothing,
    /// The device goes from this network to another.
    Moves(Net),
    /// The relay is stopped and started again.
    RelayRestarts,
    /// It stops without a word, as when its power goes, and is back.
    RelayDies,
    /// The router at home gets a new address.
    NewAddress,
    /// The device sleeps for this many seconds.
    Sleeps(u64),
    /// Once the server knows that nobody can reach it, somebody opens its port in the router by hand.
    PortOpened,
    /// The home's router is only there some time after the server, as after a power cut.
    RouterLater,
    /// The provider slows the straight way down, and only that.
    StraightSlows,
    /// The film is one file, asked for once while only the relay is there: it goes on when the straight way comes.
    OneFile,
    /// No film at first: a phone hands a television beside it an invitation's file, with a password or without.
    SetsUpTv(bool),
    /// No program at the far end: the Connect page in this browser, with an invitation.
    OpensPage(&'static str),
}

struct Row {
    name: &'static str,
    home: Net,
    away: Net,
    relay: Relay,
    then: Then,
}

/// What relay the server has a code for.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Relay {
    None,
    /// A WittyRelay on a rented computer.
    Rented,
    /// The relay in a friend's server, which is on this kind of network.
    Friend(Net),
}

const fn row(name: &'static str, home: Net, away: Net, then: Then) -> Row {
    Row {
        name,
        home,
        away,
        relay: Relay::Rented,
        then,
    }
}

const ROWS: &[Row] = &[
    Row {
        name: "server with a public address, no relay",
        home: Net::Open,
        away: Net::Home,
        relay: Relay::None,
        then: Then::Nothing,
    },
    Row {
        name: "router opens the port, no relay",
        home: Net::HomeOpens,
        away: Net::Mobile,
        relay: Relay::None,
        then: Then::Nothing,
    },
    Row {
        name: "the same, the router starts after the server",
        home: Net::Home,
        away: Net::Mobile,
        relay: Relay::None,
        then: Then::RouterLater,
    },
    row(
        "home router - home router",
        Net::Home,
        Net::Home,
        Then::Nothing,
    ),
    row(
        "home router - mobile",
        Net::Home,
        Net::Mobile,
        Then::Nothing,
    ),
    row(
        "home router - carrier's router",
        Net::Home,
        Net::Carrier,
        Then::Nothing,
    ),
    row(
        "strict router - strict router",
        Net::Strict,
        Net::Strict,
        Then::Nothing,
    ),
    row(
        "carrier's router - home router",
        Net::Carrier,
        Net::Home,
        Then::Nothing,
    ),
    row(
        "carrier's router at both ends",
        Net::Carrier,
        Net::Carrier,
        Then::Nothing,
    ),
    row(
        "device: no UDP (office)",
        Net::Home,
        Net::NoUdp,
        Then::Nothing,
    ),
    row(
        "device: only 443 and TLS (hotel)",
        Net::Home,
        Net::Only443,
        Then::Nothing,
    ),
    row("server: no UDP", Net::NoUdp, Net::Home, Then::Nothing),
    row(
        "server: only 443 and TLS",
        Net::Only443,
        Net::Home,
        Then::Nothing,
    ),
    row(
        "both ends: only 443 and TLS",
        Net::Only443,
        Net::Only443,
        Then::Nothing,
    ),
    row("device: only IPv6", Net::Home, Net::OnlyV6, Then::Nothing),
    row(
        "both ends: only IPv6",
        Net::OnlyV6,
        Net::OnlyV6,
        Then::Nothing,
    ),
    row("device: bad line", Net::Home, Net::Bad, Then::Nothing),
    row(
        "moves: home router to mobile",
        Net::Home,
        Net::Home,
        Then::Moves(Net::Mobile),
    ),
    row(
        "moves: mobile to only 443",
        Net::Home,
        Net::Mobile,
        Then::Moves(Net::Only443),
    ),
    row(
        "moves: strict at home, to mobile",
        Net::Strict,
        Net::Home,
        Then::Moves(Net::Mobile),
    ),
    row(
        "relay restarts (relayed film)",
        Net::Strict,
        Net::Strict,
        Then::RelayRestarts,
    ),
    row(
        "relay dies and is back (relayed film)",
        Net::Strict,
        Net::Strict,
        Then::RelayDies,
    ),
    row(
        "relay restarts (straight film)",
        Net::Home,
        Net::Home,
        Then::RelayRestarts,
    ),
    row(
        "new address at home (straight film)",
        Net::Home,
        Net::Home,
        Then::NewAddress,
    ),
    row(
        "new address at home (relayed film)",
        Net::Strict,
        Net::Strict,
        Then::NewAddress,
    ),
    Row {
        name: "strict - strict, a friend's server is the relay",
        home: Net::Strict,
        away: Net::Strict,
        relay: Relay::Friend(Net::Open),
        then: Then::Nothing,
    },
    Row {
        name: "the same, the friend's router opened the port",
        home: Net::Strict,
        away: Net::Strict,
        relay: Relay::Friend(Net::HomeOpens),
        then: Then::Nothing,
    },
    row(
        "port opened by hand, later",
        Net::Home,
        Net::Home,
        Then::PortOpened,
    ),
    row(
        "the straight way becomes slow",
        Net::Home,
        Net::Home,
        Then::StraightSlows,
    ),
    row(
        "a film as one file, begun through the relay",
        Net::Home,
        Net::Home,
        Then::OneFile,
    ),
    row(
        "the same one file on a bad line",
        Net::Home,
        Net::Bad,
        Then::OneFile,
    ),
    row(
        "a phone sets up a TV with a file",
        Net::Strict,
        Net::Strict,
        Then::SetsUpTv(false),
    ),
    row(
        "the same, the file has a password",
        Net::Strict,
        Net::Strict,
        Then::SetsUpTv(true),
    ),
    row("device sleeps 12 s", Net::Home, Net::Home, Then::Sleeps(12)),
];

/// Only with a built Connect page: `page=` names its folder and `node=` the program that runs its script.
const PAGES: &[Row] = &[
    row(
        "page: home router - home router",
        Net::Home,
        Net::Home,
        Then::OpensPage("chromium"),
    ),
    row(
        "page: the same in Firefox",
        Net::Home,
        Net::Home,
        Then::OpensPage("firefox"),
    ),
    row(
        "page: strict router - strict router",
        Net::Strict,
        Net::Strict,
        Then::OpensPage("chromium"),
    ),
    row(
        "page: strict - strict in Firefox",
        Net::Strict,
        Net::Strict,
        Then::OpensPage("firefox"),
    ),
    row(
        "page: carrier's router - mobile",
        Net::Carrier,
        Net::Mobile,
        Then::OpensPage("chromium"),
    ),
    row(
        "page: bad line",
        Net::Home,
        Net::Bad,
        Then::OpensPage("chromium"),
    ),
    Row {
        name: "page: router opens the port, no relay",
        home: Net::HomeOpens,
        away: Net::Home,
        relay: Relay::None,
        then: Then::OpensPage("chromium"),
    },
    Row {
        name: "page: a friend's server is the relay",
        home: Net::Strict,
        away: Net::Strict,
        relay: Relay::Friend(Net::HomeOpens),
        then: Then::OpensPage("chromium"),
    },
];

const FILM_KBPS: u64 = 8_000;
const PIECE: u64 = 1_000_000;
const RELAY_V4: &str = "45.10.0.10";
const RELAY_V6: &str = "2a0a:4580:1::10";

/// A computer's addresses and the router it is behind.
type Place = (Option<Ipv4Addr>, Option<Ipv6Addr>, Option<usize>);

/// The network's routers in the simulated world. `side` keeps the two ends apart; `nth` each network of one end.
fn build(world: &World, net: Net, side: u8, nth: u8) -> std::io::Result<Place> {
    let line = |delay_ms, jitter_ms, loss, up, down| {
        Some(Line {
            delay_ms,
            jitter_ms,
            loss,
            up,
            down,
        })
    };
    let home = line(12.0, 1.0, 0.0, 40.0, 200.0);
    let mobile = line(30.0, 6.0, 0.002, 20.0, 80.0);
    let bad = line(80.0, 20.0, 0.02, 4.0, 12.0);
    let inside = [192, 168, 10 * side + nth];
    let v4 = Some([inside[0], inside[1], inside[2], 20].into());
    let plain = Gate {
        outside: [80 + side, 20 + nth, 7, 9].into(),
        inside,
        inside6: None,
        up: None,
        shows: Shows::Same,
        udp: true,
        web_only: false,
        opens: false,
        line: home,
    };
    let gate = match net {
        Net::Open => return Ok((Some([90 + side, 1, 1, nth + 1].into()), None, None)),
        Net::Home => plain,
        Net::HomeOpens => Gate {
            opens: true,
            ..plain
        },
        Net::Strict => Gate {
            shows: Shows::PerTarget,
            ..plain
        },
        Net::Mobile => Gate {
            shows: Shows::PerTarget,
            line: mobile,
            ..plain
        },
        Net::Carrier => {
            let between = [100, 64, side * 10 + nth];
            let up = world.gate(Gate {
                inside: between,
                ..plain.clone()
            })?;
            Gate {
                outside: [100, 64, between[2], 5].into(),
                up: Some(up),
                line: None,
                ..plain
            }
        }
        Net::NoUdp => Gate {
            udp: false,
            ..plain
        },
        Net::Only443 => Gate {
            udp: false,
            web_only: true,
            ..plain
        },
        Net::OnlyV6 => {
            let net6 = [
                0x2a0a,
                0x4580,
                0x100 + u16::from(side) * 16 + u16::from(nth),
                0,
            ];
            let [a, b, c, d] = net6;
            let gate = world.gate(Gate {
                inside6: Some(net6),
                line: mobile,
                ..plain
            })?;
            return Ok((
                None,
                Some(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0x20)),
                Some(gate),
            ));
        }
        Net::Bad => Gate { line: bad, ..plain },
    };
    Ok((v4, None, Some(world.gate(gate)?)))
}

struct Tools {
    connect: PathBuf,
    relay: PathBuf,
    page: PathBuf,
    node: PathBuf,
    work: PathBuf,
    keep: bool,
    /// Programs from before relay codes: an address and a key, on port 4001.
    old: bool,
}

#[derive(Default, Clone, Debug)]
struct Outcome {
    path: String,
    connected: Option<f64>,
    picture: Option<f64>,
    straight: Option<f64>,
    mbit: f64,
    gap: Option<f64>,
    after: String,
    words: String,
}

/// A program in the simulated world, and what it says in JSON lines.
struct Program {
    child: Child,
    input: Option<ChildStdin>,
    said: watch::Receiver<Vec<(Instant, Value)>>,
}

impl Program {
    fn start(
        world: &World,
        host: usize,
        program: &Path,
        args: &[&str],
        env: &[(&str, String)],
        log: &Path,
    ) -> std::io::Result<Program> {
        let mut c = Command::new("ip");
        c.args(["netns", "exec", &world.space(host)])
            .arg(program)
            .args(args)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(std::fs::File::create(
                log.with_extension("err"),
            )?))
            .kill_on_drop(true);
        let mut child = c.spawn()?;
        let (tell, said) = watch::channel(Vec::new());
        let out = child.stdout.take();
        let mut file = std::fs::File::create(log)?;
        let from = Instant::now();
        tokio::spawn(async move {
            let Some(out) = out else { return };
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = std::io::Write::write_all(
                    &mut file,
                    format!("{:.2} {line}\n", from.elapsed().as_secs_f64()).as_bytes(),
                );
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    tell.send_modify(|all| all.push((Instant::now(), v)));
                }
            }
        });
        let input = child.stdin.take();
        Ok(Program { child, input, said })
    }

    async fn say(&mut self, line: &Value) {
        let text = match line {
            Value::String(s) => format!("{s}\n"),
            other => format!("{other}\n"),
        };
        if let Some(input) = &mut self.input {
            let _ = input.write_all(text.as_bytes()).await;
            let _ = input.flush().await;
        }
    }

    async fn hears(
        &self,
        wait: Duration,
        what: impl Fn(&Value) -> bool,
    ) -> Option<(Instant, Value)> {
        let mut said = self.said.clone();
        timeout(wait, async {
            loop {
                if let Some(found) = said.borrow_and_update().iter().find(|(_, v)| what(v)) {
                    return Some(found.clone());
                }
                said.changed().await.ok()?;
            }
        })
        .await
        .ok()?
    }

    /// Waits until its latest state says this.
    async fn says_now(&self, what: &str, value: &str, secs: u64) -> bool {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            let now = self
                .said
                .borrow()
                .iter()
                .rev()
                .find(|(_, v)| v["type"] == "state")
                .is_some_and(|(_, v)| v[what] == value);
            if now {
                return true;
            }
            sleep(Duration::from_millis(500)).await;
        }
        false
    }

    fn path(&self) -> String {
        let said = self.said.borrow();
        said.iter()
            .rev()
            .find(|(_, v)| v["type"] == "state")
            .and_then(|(_, v)| v["path"].as_str())
            .unwrap_or("")
            .to_owned()
    }
}

/// The server's web side: a film of any length, in pieces.
async fn film_server(space: &str) -> std::io::Result<u16> {
    let socket = socket_in(space)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into())?;
    socket.listen(64)?;
    let listener = TcpListener::from_std(socket.into())?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        let block = vec![7_u8; 65_536];
        while let Ok((mut s, _)) = listener.accept().await {
            let block = block.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0; 2048];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&head);
                if text.starts_with("POST ") {
                    // The page signs in with the code it was given.
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"token\":\"testbed\"}").await;
                    return;
                }
                let size: u64 = text
                    .split_whitespace()
                    .nth(1)
                    .and_then(|p| p.rsplit('/').next()?.parse().ok())
                    .unwrap_or(0);
                // A part of it, as `bytes=from-` or `bytes=from-to`.
                let part = text
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("range: bytes=")?
                            .split('-')
                            .next()?
                            .parse()
                            .ok()
                    })
                    .filter(|from: &u64| *from < size);
                let from = part.unwrap_or(0);
                let is = match part {
                    Some(_) => format!(
                        "206 Partial Content\r\nContent-Range: bytes {from}-{}/{size}",
                        size - 1
                    ),
                    None => "200 OK".to_owned(),
                };
                let size = size - from;
                let head = format!(
                    "HTTP/1.1 {is}\r\nAccept-Ranges: bytes\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(head.as_bytes()).await;
                let mut left = size;
                while left > 0 {
                    let n = left.min(block.len() as u64) as usize;
                    if s.write_all(&block[..n]).await.is_err() {
                        return;
                    }
                    left -= n as u64;
                }
            });
        }
    });
    Ok(port)
}

/// Gets so many bytes through the device's local port. `Ok` when all of them came.
async fn get(
    space: &str,
    port: u16,
    secret: &str,
    size: u64,
    wait: Duration,
) -> Result<Duration, String> {
    let from = Instant::now();
    let came = AtomicU64::new(0);
    let talk = async {
        let socket = socket_in(space).map_err(|e| e.to_string())?;
        let mut s = TcpSocket::from_std_stream(socket.into())
            .connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())
            .await
            .map_err(|e| e.to_string())?;
        let ask = format!(
            "GET /{size} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nx-witty-connect: {secret}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(ask.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = vec![0; 65_536];
        let (mut got, mut start) = (0_u64, Vec::new());
        loop {
            let n = s.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if start.len() < 64 {
                start.extend_from_slice(&buf[..n.min(64)]);
            }
            got += n as u64;
            came.store(got, Relaxed);
        }
        if start.starts_with(b"HTTP/1.1 200") && got >= size {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&start)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned())
        }
    };
    let pace = async {
        let (mut last, mut all) = (0, Vec::new());
        loop {
            sleep(Duration::from_secs(1)).await;
            let now = came.load(Relaxed) / 1000;
            all.push((now - last).to_string());
            last = now;
            if std::env::var_os("PACE").is_some() {
                eprintln!("{port} {}", all.join(" "));
            }
        }
    };
    let talk = async {
        tokio::select! { done = talk => done, () = pace => Err(String::new()) }
    };
    match timeout(wait, talk).await {
        Ok(Ok(())) => Ok(from.elapsed()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(format!("{} KB in {wait:?}", came.load(Relaxed) / 1000)),
    }
}

/// Plays one file for so long, at the film's own speed, from the moment there is any way. Where a request ends early the
/// rest is asked for, as players do. Says the longest wait for data and how often it was asked again.
async fn one_file(space: &str, port: u16, secret: &str, secs: u64) -> Result<(f64, u32), String> {
    let size = secs * FILM_KBPS / 8 * 1000;
    let (mut got, mut asked, mut longest) = (0, 0, 0.0_f64);
    let from = Instant::now();
    let mut last = from;
    while got < size {
        if last.elapsed() > Duration::from_secs(15) {
            return Err(format!("the file stood still after {got} bytes"));
        }
        asked += 1;
        let talk = async {
            let socket = socket_in(space)?;
            let mut s = TcpSocket::from_std_stream(socket.into())
                .connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())
                .await?;
            let ask = format!(
                "GET /{size} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nx-witty-connect: {secret}\r\nRange: bytes={got}-\r\nConnection: close\r\n\r\n"
            );
            s.write_all(ask.as_bytes()).await?;
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(s.read_u8().await?);
            }
            Ok::<_, std::io::Error>(head.starts_with(b"HTTP/1.1 206").then_some(s))
        };
        let Ok(Ok(Some(mut s))) = timeout(Duration::from_secs(10), talk).await else {
            sleep(Duration::from_millis(200)).await;
            continue;
        };
        let mut buf = vec![0; 65_536];
        while got < size {
            let wait = Instant::now();
            match timeout(Duration::from_secs(15), s.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => got += n as u64,
                Err(_) => return Err(format!("the file stood still after {got} bytes")),
                _ => break,
            }
            longest = longest.max(wait.elapsed().as_secs_f64());
            last = Instant::now();
            // No faster than it plays.
            let due = from + Duration::from_millis(got * 8 / FILM_KBPS);
            tokio::time::sleep_until(due.into()).await;
        }
    }
    Ok((longest, asked - 1))
}

/// The relay's own settings: a public address on both kinds of internet, and nothing held back.
fn relay_env(tools: &Tools, dir: &Path) -> Vec<(&'static str, String)> {
    let mut env = vec![
        (
            "WITTYRELAY_DATA_DIR",
            dir.join("relay").display().to_string(),
        ),
        ("WITTYRELAY_HTTP", "127.0.0.1:0".into()),
        ("WITTYRELAY_LOG_LEVEL", "debug".into()),
        ("WITTYRELAY_KBPS", "0".into()),
        ("WITTYRELAY_TOTAL_KBPS", "0".into()),
    ];
    if tools.old {
        env.push(("WITTYRELAY_KEYS", OLD_KEY.into()));
        env.push(("WITTYRELAY_ANNOUNCE", relay_addrs(true, "").join(",")));
    } else {
        env.push(("WITTYRELAY_ADDRESS", format!("{RELAY_V4},{RELAY_V6}")));
    }
    env
}

const OLD_KEY: &str = "testbed-key-0123456789";

/// The relay's addresses, the quickest first.
fn relay_addrs(old: bool, tail: &str) -> Vec<String> {
    let (port, tcp) = if old { (4001, "") } else { (443, "/tls") };
    [format!("/ip4/{RELAY_V4}"), format!("/ip6/{RELAY_V6}")]
        .iter()
        .flat_map(|ip| {
            [
                format!("{ip}/udp/{port}/quic-v1{tail}"),
                format!("{ip}/tcp/{port}{tcp}{tail}"),
            ]
        })
        .collect()
}

async fn relay_starts(
    tools: &Tools,
    world: &World,
    host: usize,
    dir: &Path,
    n: u32,
) -> std::io::Result<Program> {
    let env = relay_env(tools, dir);
    Program::start(
        world,
        host,
        &tools.relay,
        &[],
        &env,
        &dir.join(format!("relay-{n}.log")),
    )
}

/// The relay's code, as its owner gets it: from the command line.
async fn relay_code(tools: &Tools, space: &str, dir: &Path) -> std::io::Result<Option<String>> {
    for _ in 0..50 {
        let said = {
            let program = tools.relay.display().to_string();
            let args = ["netns", "exec", space, &program, "code"];
            output(Path::new("ip"), &args, &relay_env(tools, dir))?
        };
        if let Some(code) = said
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("wittyrelay:"))
        {
            return Ok(Some(code.to_owned()));
        }
        sleep(Duration::from_millis(100)).await;
    }
    Ok(None)
}

fn output(program: &Path, args: &[&str], env: &[(&str, String)]) -> std::io::Result<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn key(tools: &Tools) -> std::io::Result<(String, String)> {
    let v: Value =
        serde_json::from_str(&output(&tools.connect, &["keygen"], &[])?).unwrap_or_default();
    Ok((
        v["key"].as_str().unwrap_or_default().into(),
        v["deviceId"].as_str().unwrap_or_default().into(),
    ))
}

/// A friend's server that is a relay for whoever has its code, and a code.
async fn friend(
    tools: &Tools,
    world: &World,
    host: usize,
    dir: &Path,
) -> std::io::Result<(Program, String)> {
    let (key, id) = key(tools)?;
    let secret = "00112233445566778899aabbccddeeff";
    let log = dir.join("friend.log");
    let mut program = Program::start(world, host, &tools.connect, &["server"], &[], &log)?;
    program.say(&json!("testbed-friend")).await;
    program
        .say(&json!({
            "type": "settings", "key": key, "id": id, "name": "Friend", "port": 24000, "httpPort": 1,
            "layers": {"dht": false, "relay": true, "holePunch": true, "portMap": true, "ipv6": true},
            "devicesOnly": true, "relayKbps": 0, "staticRelays": [], "ownRelays": [],
            "relay": {"kbps": 0, "totalKbps": 0, "maxHeight": 0, "servers": 4, "circuits": 4,
                "codes": [{"id": "a", "key": secret, "most": 1, "servers": []}]},
            "devices": [], "enrolIds": [], "joins": [], "limits": limits(),
        }))
        .await;
    // Its address on the internet: its own, or the one its router opened the port on.
    let outside = |v: &Value| -> Option<Ipv4Addr> {
        v["addrs"].as_array()?.iter().find_map(|a| {
            let ip = a.as_str()?.strip_prefix("/ip4/")?.split('/').next()?;
            let ip: Ipv4Addr = ip.parse().ok()?;
            (!ip.is_private() && !ip.is_loopback()).then_some(ip)
        })
    };
    let heard = program
        .hears(Duration::from_secs(12), |v| outside(v).is_some())
        .await;
    let ip = heard.and_then(|(_, v)| outside(&v));
    let (Some(ip), Some(relay), Some(key)) = (ip, relay_of(&id), key_of(secret)) else {
        return Err(std::io::Error::other("the friend's server has no address"));
    };
    let places = vec![wittyrelay_code::Place::Ip(ip.into())];
    let code = RelayCode {
        relay,
        key,
        port: 24000,
        places,
    };
    Ok((program, code.text()))
}

fn limits() -> Value {
    json!({"enrolSecs": 15, "joinSecs": 60, "enrolTriesPerKey": 5, "enrolTriesAll": 60,
        "enrolTriesPerAddress": 10, "streamsPerDevice": 48, "relayDevices": 1024})
}

async fn try_row(tools: &Tools, row: &Row, nth: usize) -> std::io::Result<Outcome> {
    let dir = tools.work.join(format!("{nth:02}"));
    std::fs::create_dir_all(dir.join("relay"))?;
    let mut done = Outcome::default();
    let world = World::new(nth)?;
    let relay_host = world.host()?;
    let (v4, v6, gate) = match row.relay {
        Relay::Friend(net) => build(&world, net, 3, 1)?,
        _ => (RELAY_V4.parse().ok(), RELAY_V6.parse().ok(), None),
    };
    world.joins(relay_host, v4, v6, gate)?;
    let home = world.host()?;
    let (v4, v6, home_gate) = build(&world, row.home, 1, 1)?;
    world.joins(home, v4, v6, home_gate)?;
    let home_at = v4;
    let away = world.host()?;
    let (v4, v6, gate) = build(&world, row.away, 2, 1)?;
    world.joins(away, v4, v6, gate)?;
    let at = world.space(away);
    // For finding out why a row fails: what passes both ends, as DUMP=1 testbed/run asks for.
    if std::env::var_os("DUMP").is_some() {
        for (host, name) in [(home, "home"), (away, "away")] {
            Command::new("ip")
                .args(["netns", "exec", &world.space(host), "tcpdump", "-Z", "root"])
                .args(["-ni", "eth0", "-s", "100", "-U", "-w"])
                .arg(dir.join(format!("{name}.pcap")))
                .stderr(Stdio::null())
                .spawn()?;
        }
    }

    let mut relay = None;
    let mut relays: Vec<String> = Vec::new();
    let mut code = None;
    if let Relay::Friend(_) = row.relay {
        let (program, text) = friend(tools, &world, relay_host, &dir).await?;
        relays = RelayCode::read(&text)
            .map(|c| c.addrs())
            .unwrap_or_default();
        code = Some(text);
        relay = Some(program);
    }
    if row.relay == Relay::Rented {
        let id = output(&tools.relay, &["id"], &relay_env(tools, &dir))?;
        relay = Some(relay_starts(tools, &world, relay_host, &dir, 1).await?);
        relays = relay_addrs(tools.old, &format!("/p2p/{id}"));
        if !tools.old {
            code = relay_code(tools, &world.space(relay_host), &dir).await?;
        }
        sleep(Duration::from_millis(500)).await;
    }

    let film = film_server(&world.space(home)).await?;
    let (server_key, server_id) = key(tools)?;
    let (device_key, device_id) = key(tools)?;
    let mut server = Program::start(
        &world,
        home,
        &tools.connect,
        &["server"],
        &[],
        &dir.join("server.log"),
    )?;
    server.say(&json!("testbed-secret")).await;
    let old = relays
        .iter()
        .find(|r| (row.home == Net::OnlyV6) == r.starts_with("/ip6"))
        .cloned();
    let own: Vec<Value> = if tools.old {
        old.iter()
            .map(|a| json!({"addr": a, "key": OLD_KEY}))
            .collect()
    } else {
        code.iter().map(|c| json!(c)).collect()
    };
    let layers =
        json!({"dht": false, "relay": true, "holePunch": true, "portMap": true, "ipv6": true});
    let mut settings = json!({
            "type": "settings", "key": server_key, "id": server_id, "name": "Testbed", "port": 24000, "httpPort": film,
            "layers": layers, "devicesOnly": true, "relayKbps": 0, "relayForOthers": false, "shareKbps": 0,
            "shareMaxHeight": 0, "staticRelays": [],
            "ownRelays": own,
            "devices": [device_id], "enrolIds": [], "joins": [],
            "limits": limits(),
    });
    let sets_up = match row.then {
        Then::SetsUpTv(locked) => Some(television::Setup {
            tools,
            world: &world,
            dir: &dir,
            gate,
            server_key: &server_key,
            server_id: &server_id,
            locked,
        }),
        Then::OpensPage(_) => Some(television::Setup {
            tools,
            world: &world,
            dir: &dir,
            gate,
            server_key: &server_key,
            server_id: &server_id,
            locked: true,
        }),
        _ => None,
    };
    if sets_up.is_some() {
        settings["devices"] = json!([]);
        settings["enrolIds"] = json!([television::enrol_id()]);
    }
    server.say(&settings).await;
    // The server has been up for a while when a device calls: registered, or known not to be.
    let registered = |v: &Value| v["type"] == "state" && v["ownRelays"][0]["state"] == "ok";
    if row.relay != Relay::None
        && server
            .hears(Duration::from_secs(15), registered)
            .await
            .is_none()
    {
        done.words = "server never got onto the relay".into();
    } else if row.relay == Relay::None {
        let late = row.then == Then::RouterLater;
        if let (true, Some(gate)) = (late, home_gate) {
            sleep(Duration::from_secs(8)).await;
            world.opener(gate)?;
        }
        server
            .hears(Duration::from_secs(if late { 90 } else { 6 }), |v| {
                v["type"] == "addrs"
                    && v["addrs"].to_string().contains(if row.home == Net::Open {
                        "91.1.1.2"
                    } else {
                        "81.21.7.9"
                    })
            })
            .await;
        sleep(Duration::from_millis(500)).await;
    }
    sleep(Duration::from_secs(1)).await;
    // What the device was told when it was let in, on the same network at home or by an invite.
    let told = |what: &str| -> Vec<String> {
        let said = server.said.borrow();
        let last = said.iter().rev().find(|(_, v)| v["type"] == "addrs");
        let list = last.and_then(|(_, v)| v[what].as_array());
        list.into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(str::to_owned))
            .collect()
    };
    let (mut addrs, web) = (told("addrs"), told("web"));
    addrs.truncate(12);
    if let (Some(setup), Then::OpensPage(browser)) = (&sets_up, row.then) {
        return setup
            .page(away, browser, &mut server, settings, addrs, web)
            .await;
    }
    if let Some(setup) = sets_up {
        return setup.run(away, &mut server, settings, addrs, &relays).await;
    }

    let mut device = Program::start(
        &world,
        away,
        &tools.connect,
        &[],
        &[],
        &dir.join("device.log"),
    )?;
    let from = Instant::now();
    device.say(&json!({"key": device_key, "server": server_id, "addrs": addrs, "relays": relays, "layers": layers, "port": 0})).await;
    let Some((_, ready)) = device
        .hears(Duration::from_secs(10), |v| v["type"] == "ready")
        .await
    else {
        done.words = "the device's program didn't start".into();
        return Ok(done);
    };
    let port = ready["port"].as_u64().unwrap_or(0) as u16;
    let secret = ready["secret"].as_str().unwrap_or_default().to_owned();
    let through = |v: &Value| {
        v["type"] == "state" && matches!(v["path"].as_str(), Some("local" | "direct" | "relayed"))
    };
    if row.then == Then::OneFile {
        let (played, connected) = tokio::join!(
            one_file(&at, port, &secret, 60),
            device.hears(Duration::from_secs(25), through)
        );
        done.connected = connected.map(|(at, _)| (at - from).as_secs_f64());
        done.path = device.path();
        match played {
            Ok((longest, again)) => {
                done.picture = done.connected;
                (done.gap, done.mbit) = (Some(longest), FILM_KBPS as f64 / 1000.0);
                done.after = device.path();
                done.words = format!("a minute of it, asked again {again} times");
            }
            Err(e) => done.words = e,
        }
        return Ok(done);
    }
    let (picture, connected) = tokio::join!(
        async {
            let until = Instant::now() + Duration::from_secs(25);
            while Instant::now() < until {
                if get(&at, port, &secret, 2_000_000, Duration::from_secs(20))
                    .await
                    .is_ok()
                {
                    return Some(from.elapsed().as_secs_f64());
                }
                sleep(Duration::from_millis(200)).await;
            }
            None
        },
        device.hears(Duration::from_secs(25), through),
    );
    done.connected = connected.map(|(at, _)| (at - from).as_secs_f64());
    done.picture = picture;
    done.path = device.path();
    if picture.is_none() {
        let error = device.said.borrow().iter().rev().find_map(|(_, v)| {
            v["error"]
                .as_str()
                .filter(|e| !e.is_empty())
                .map(str::to_owned)
        });
        if done.words.is_empty() {
            done.words = error.unwrap_or_else(|| "nothing came through".into());
        }
        done.words = done.words.chars().take(70).collect();
        return Ok(done);
    }
    // A film, played as a player does: twenty seconds ahead, a piece at a time.
    sleep(Duration::from_secs(3)).await;
    done.straight = device
        .hears(Duration::from_millis(1), |v| {
            v["type"] == "state" && matches!(v["path"].as_str(), Some("local" | "direct"))
        })
        .await
        .map(|(at, _)| (at - from).as_secs_f64());
    done.path = device.path();
    match get(&at, port, &secret, 8 * PIECE, Duration::from_secs(12)).await {
        Ok(t) => done.mbit = 64.0 / t.as_secs_f64(),
        Err(e) => done.words = format!("then: {e}"),
    }
    if tools.keep {
        std::fs::write(dir.join("network.txt"), world.describe())?;
    }
    if matches!(
        row.then,
        Then::Nothing | Then::RouterLater | Then::SetsUpTv(_) | Then::OpensPage(_) | Then::OneFile
    ) {
        return Ok(done);
    }
    if row.then == Then::PortOpened {
        // How long until the server says the right thing, before and after.
        let from = Instant::now();
        if !server.says_now("reachability", "private", 100).await {
            done.words = "it never said that nobody can reach it".into();
            return Ok(done);
        }
        done.words = format!("\"no\" after {:.0} s", from.elapsed().as_secs_f64());
        // Its other addresses may still be being tried for the first time.
        sleep(Duration::from_secs(75)).await;
        if let (Some(g), Some(to)) = (home_gate, home_at) {
            world.open_port(g, 24000, to)?;
        }
        let from = Instant::now();
        if server.says_now("reachability", "public", 330).await {
            done.gap = Some(from.elapsed().as_secs_f64());
            done.after = "reachable".into();
        }
        return Ok(done);
    }
    // The other network is there before the device goes to it.
    let next = match row.then {
        Then::Moves(to) => Some(build(&world, to, 2, 2)?),
        _ => None,
    };
    let _ = get(&at, port, &secret, PIECE, Duration::from_secs(10)).await;
    let broken = Instant::now();
    let mut steps: Vec<(&str, Instant)> = Vec::new();
    match row.then {
        Then::Nothing
        | Then::PortOpened
        | Then::RouterLater
        | Then::SetsUpTv(_)
        | Then::OpensPage(_)
        | Then::OneFile => {}
        Then::StraightSlows => {
            if let Some(g) = home_gate {
                world.slow(g, [82, 21, 7, 9].into(), 250)?;
            }
            // How long until the film's pieces come faster than it plays again.
            let mut quick = 0;
            while quick < 4 && broken.elapsed() < Duration::from_secs(60) {
                let from = Instant::now();
                let came = get(&at, port, &secret, PIECE, Duration::from_secs(15)).await;
                let quickly =
                    came.is_ok() && from.elapsed() < Duration::from_millis(PIECE * 8 / FILM_KBPS);
                quick = if quickly { quick + 1 } else { 0 };
                if quick == 1 {
                    done.gap = Some(broken.elapsed().as_secs_f64());
                }
                sleep(Duration::from_millis(PIECE * 8 / FILM_KBPS / 4)).await;
            }
            done.after = device.path();
            if quick < 4 {
                (done.gap, done.words) = (None, "the film stayed slow".into());
                return Ok(done);
            }
            // It has to stay quick: either end closes connections it doesn't need after a while.
            let (since, mut slow, mut longest) = (Instant::now(), 0, 0.0_f64);
            while since.elapsed() < Duration::from_secs(60) {
                let from = Instant::now();
                let came = get(&at, port, &secret, PIECE, Duration::from_secs(15)).await;
                let took = from.elapsed();
                longest = longest.max(took.as_secs_f64());
                if came.is_err() || took > Duration::from_millis(PIECE * 8 / FILM_KBPS) {
                    slow += 1;
                }
                sleep(Duration::from_millis(PIECE * 8 / FILM_KBPS).saturating_sub(took)).await;
            }
            done.after = device.path();
            done.words = format!("then {slow} slow pieces in a minute, the longest {longest:.1} s");
            if slow > 0 {
                done.gap = None;
            }
            return Ok(done);
        }
        Then::Moves(_) => {
            if let Some((v4, v6, gate)) = next {
                world.joins(away, v4, v6, gate)?;
            }
            steps.push(("joined", Instant::now()));
            sleep(Duration::from_millis(300)).await;
            steps.push(("the program is told", Instant::now()));
            // As the phone's system says it to the app.
            device.say(&json!({"type": "networkChanged"})).await;
        }
        Then::RelayRestarts | Then::RelayDies => {
            if let Some(mut old) = relay.take() {
                if row.then == Then::RelayRestarts {
                    let pid = old.child.id().unwrap_or(0).to_string();
                    let _ = std::process::Command::new("kill").arg(&pid).status();
                    let _ = timeout(Duration::from_secs(5), old.child.wait()).await;
                }
                let _ = old.child.kill().await;
            }
            sleep(Duration::from_secs(1)).await;
            relay = Some(relay_starts(tools, &world, relay_host, &dir, 2).await?);
        }
        Then::NewAddress => {
            if let Some(g) = home_gate {
                world.new_address(g, [83, 50, 7, 9].into())?;
            }
        }
        Then::Sleeps(secs) => {
            let pid = device.child.id().unwrap_or(0).to_string();
            let _ = std::process::Command::new("kill")
                .args(["-STOP", &pid])
                .status();
            sleep(Duration::from_secs(secs)).await;
            world.forget()?;
            let _ = std::process::Command::new("kill")
                .args(["-CONT", &pid])
                .status();
            device.say(&json!({"type": "networkChanged"})).await;
        }
    }
    let awake = if matches!(row.then, Then::Sleeps(_)) {
        Instant::now()
    } else {
        broken
    };
    // Pieces in step with the film until eight have come in a row; how long the longest wait for one was.
    let (mut good, mut last, mut gap) = (0, awake, 0.0_f64);
    while good < 8 && awake.elapsed() < Duration::from_secs(30) {
        if get(&at, port, &secret, PIECE, Duration::from_secs(10))
            .await
            .is_ok()
        {
            gap = gap.max(last.elapsed().as_secs_f64());
            last = Instant::now();
            good += 1;
            if good == 1 {
                steps.push(("a piece came", last));
            }
            sleep(Duration::from_millis(PIECE * 8 / FILM_KBPS / 4)).await;
        } else {
            good = 0;
            sleep(Duration::from_millis(100)).await;
        }
    }
    if std::env::var_os("STEPS").is_some() {
        // What happened when, in milliseconds since the network went.
        let since = |at: Instant| at.saturating_duration_since(broken).as_millis();
        let mut all: Vec<(u128, String)> = steps
            .iter()
            .map(|(what, at)| (since(*at), (*what).to_owned()))
            .collect();
        for (at, v) in device.said.borrow().iter().filter(|(at, _)| *at > broken) {
            all.push((
                since(*at),
                format!("{} {}", v["type"], v["path"]).replace('"', ""),
            ));
        }
        all.sort();
        for (at, what) in all.iter().take(14) {
            eprintln!("{:<34} {at:>6} ms  {what}", row.name);
        }
    }
    done.after = device.path();
    done.gap = (good >= 8).then_some(gap);
    if done.gap.is_none() {
        done.words = "the film stopped".into();
    }
    drop(relay);
    Ok(done)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts: HashMap<&str, &str> = HashMap::new();
    let mut only = Vec::new();
    for a in &args {
        match a.split_once('=') {
            Some((k, v)) => {
                opts.insert(k, v);
            }
            None => only.push(a.to_lowercase()),
        }
    }
    let path = |name: &str| opts.get(name).map(PathBuf::from).unwrap_or_default();
    let tools = Arc::new(Tools {
        connect: path("connect"),
        relay: path("relay"),
        page: path("page"),
        node: path("node"),
        work: path("work"),
        keep: opts.contains_key("keep"),
        old: opts.contains_key("old"),
    });
    std::fs::create_dir_all(&tools.work)?;
    world::prepare()?;
    let at_once = Arc::new(Semaphore::new(
        opts.get("at-once")
            .and_then(|n| n.parse().ok())
            .unwrap_or(8),
    ));
    let mut tasks = Vec::new();
    let pages = if page::there(&tools) { PAGES } else { &[] };
    for (i, row) in ROWS.iter().chain(pages).enumerate() {
        if !only.is_empty()
            && !only
                .iter()
                .any(|o| row.name.to_lowercase().contains(o.as_str()))
        {
            continue;
        }
        let (tools, at_once) = (tools.clone(), at_once.clone());
        tasks.push((
            row,
            tokio::spawn(async move {
                let _slot = at_once.acquire().await;
                try_row(&tools, row, i).await
            }),
        ));
    }
    let from = Instant::now();
    println!(
        "{:<37} {:<8} {:>9} {:>8} {:>9} {:>7} {:>16}  note",
        "network", "way", "connected", "picture", "straight", "Mbit/s", "longest wait"
    );
    let (mut works, mut all) = (0, 0);
    for (row, task) in tasks {
        let done = match task.await {
            Ok(Ok(done)) => done,
            Ok(Err(e)) => Outcome {
                words: e.to_string(),
                ..Outcome::default()
            },
            Err(e) => Outcome {
                words: e.to_string(),
                ..Outcome::default()
            },
        };
        let secs = |v: Option<f64>| v.map_or("-".into(), |v| format!("{v:.1} s"));
        let ok = done.picture.is_some()
            && (matches!(
                row.then,
                Then::Nothing | Then::RouterLater | Then::SetsUpTv(_) | Then::OpensPage(_)
            ) || done.gap.is_some());
        all += 1;
        works += usize::from(ok);
        let then = if matches!(
            row.then,
            Then::Nothing | Then::RouterLater | Then::SetsUpTv(_) | Then::OpensPage(_)
        ) {
            String::new()
        } else {
            format!("{} {}", secs(done.gap), done.after)
        };
        println!(
            "{:<37} {:<8} {:>9} {:>8} {:>9} {:>7.1} {:>16}  {}{}",
            row.name,
            if ok || done.picture.is_some() {
                &done.path
            } else {
                "NOTHING"
            },
            secs(done.connected),
            secs(done.picture),
            secs(done.straight),
            done.mbit,
            then,
            if ok { "" } else { "FAILS " },
            done.words
        );
    }
    println!(
        "{works} of {all} work; {:.0} s in all. Simulated networks: not tried between two real networks.",
        from.elapsed().as_secs_f64()
    );
    if !tools.keep {
        let _ = std::fs::remove_dir_all(&tools.work);
    }
    Ok(())
}

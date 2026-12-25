// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! wittyrelay            run (configured by file and environment: see README)
//! wittyrelay code       show the relay code, as text and QR, to give to a server
//! wittyrelay code new [name] [servers]   make another one
//! wittyrelay codes      list the codes and how many servers use each
//! wittyrelay take-back <code's id>       take one back: its servers are cut off at once
//! wittyrelay status     whether it runs, where, and for how many
//! wittyrelay public     open this relay to everybody, and look after it
//! wittyrelay list-key <file>             make the key that signs a list of public relays
//! wittyrelay list-sign <file> <relays>   sign one: relays is a JSON file, the signed list is printed
//! wittyrelay id         print the relay's ID (making its key if there is none)
//! wittyrelay health     exit 0 if the relay on this machine answers (for Docker)
//! wittyrelay admin-password   set the admin page's password, read from standard input
//! wittyrelay version

use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use wittyrelay::VERSION;
use wittyrelay::admin;
use wittyrelay::config::{self, Config};
use wittyrelay::control;
use wittyrelay::http;
use wittyrelay::httpd;
use wittyrelay::logring::{Level, LogRing, Logger};
use wittyrelay::service::{Relay, id_of, load_key};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1) {
        Some(name) => command(name),
        None => run(),
    };
    ExitCode::from(code)
}

fn command(name: &str) -> u8 {
    match name {
        "code" | "codes" | "take-back" | "status" => talk(name),
        "public" => public(),
        "list-key" | "list-sign" => list(name),
        "id" => {
            let cfg = match config::load() {
                Ok(c) => c,
                Err((_, e)) => {
                    eprintln!("{e}");
                    return 1;
                }
            };
            match load_key(&cfg.data_dir) {
                Ok(k) => {
                    println!("{}", id_of(&k));
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        "health" => health_check(),
        "admin-password" => admin_password(),
        "version" | "-version" | "--version" => {
            println!("wittyrelay {VERSION}");
            0
        }
        "help" | "-h" | "--help" => {
            println!(
                "wittyrelay                          run
wittyrelay code                     show the relay code, to give to a server
wittyrelay code new [name] [n]      make another one, for up to n servers
wittyrelay public                   open this relay to everybody, and look after it
wittyrelay codes                    list them
wittyrelay take-back <id>           take one back; its servers are cut off at once
wittyrelay status                   whether it runs, where, and for how many
wittyrelay admin-password           set the admin page's password
wittyrelay id | health | version"
            );
            0
        }
        _ => {
            eprintln!("unknown command {name:?}");
            2
        }
    }
}

/// The data folder, whatever else is wrong with the configuration.
fn data_dir() -> String {
    match config::load() {
        Ok(c) | Err((c, _)) => c.data_dir,
    }
}

/// The commands that ask the relay that runs.
fn talk(name: &str) -> u8 {
    let rest: Vec<String> = std::env::args().skip(2).collect();
    let word = |i: usize| rest.get(i).map(String::as_str).unwrap_or_default();
    let (method, path, body) = match name {
        "code" if word(0) == "new" => (
            "POST",
            "/code",
            json!({"new": true, "name": word(1), "servers": word(2).parse::<u32>().ok()}),
        ),
        "code" => ("POST", "/code", json!({"id": word(0)})),
        "codes" => ("GET", "/codes", json!({})),
        "take-back" if !word(0).is_empty() => ("POST", "/take-back", json!({"id": word(0)})),
        "take-back" => {
            eprintln!("Which one? See: wittyrelay codes");
            return 2;
        }
        _ => ("GET", "/status", json!({})),
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    let said = match rt.block_on(control::ask(&data_dir(), method, path, &body)) {
        Ok(said) => said,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match name {
        "code" => show_code(said["code"].as_str().unwrap_or_default()),
        "take-back" => println!("Taken back. The servers that used it are cut off."),
        "codes" => {
            let list = said["codes"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("No codes yet. Make one with: wittyrelay code");
            }
            for c in list {
                println!(
                    "{}  {} of {} servers  {}",
                    c["id"].as_str().unwrap_or_default(),
                    c["servers"],
                    c["most"],
                    c["name"].as_str().unwrap_or_default()
                );
            }
        }
        _ => {
            let places: Vec<&str> = said["places"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str())
                .collect();
            println!(
                "Running on port {} (UDP and TCP) at {}. Servers: {}. Connections passing through: {}.",
                said["port"],
                if places.is_empty() {
                    "an address that isn't known yet".to_owned()
                } else {
                    places.join(" and ")
                },
                said["servers"],
                said["circuits"]
            );
            if said["port"] != 443 {
                println!(
                    "Port 443 is taken here, so networks that only let the web through can't use this relay."
                );
            }
        }
    }
    0
}

fn show_code(code: &str) {
    if let Some(qr) = wittyrelay::code::qr_text(code) {
        println!("{qr}");
    }
    println!("Your relay code:\n\n{code}\n");
    println!(
        "In WittyMediaServer: Settings, Away from home, Add a relay. Paste it there, or scan the picture."
    );
    println!("Whoever has this code can use your relay, so send it only to people you know.");
}

/// The signed list of public relays, for whoever keeps one.
fn list(name: &str) -> u8 {
    match list_or(name) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn list_or(name: &str) -> Result<String, String> {
    use base64::Engine as _;
    use wittyrelay_file::list::{List, public_half};
    let b64 = base64::engine::general_purpose::STANDARD;
    let args: Vec<String> = std::env::args().skip(2).collect();
    let path = args.first().ok_or("Name the file the key is kept in.")?;
    if name == "list-key" {
        if std::path::Path::new(path).exists() {
            return Err(format!(
                "There is a file {path} already. It is left as it is."
            ));
        }
        let mut key = [0u8; 32];
        wittyrelay::util::fill_random(&mut key);
        wittyrelay::settings::write_atomic(std::path::Path::new(path), b64.encode(key).as_bytes())
            .map_err(|e| e.to_string())?;
        return Ok(format!(
            "The key is in {path}. Keep it off the internet, and a copy in a safe place.\n\
             Its public half, for WittyMediaServer:\n\n{}",
            b64.encode(public_half(&key))
        ));
    }
    let key = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let key: [u8; 32] = b64
        .decode(key.trim())
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or("That file holds no key.")?;
    let relays = args.get(1).ok_or("Name the file with the relays.")?;
    let relays = std::fs::read_to_string(relays).map_err(|e| format!("{relays}: {e}"))?;
    let relays =
        serde_json::from_str(&relays).map_err(|e| format!("The relays can't be read: {e}"))?;
    let days = args
        .get(2)
        .map_or(Ok(60), |d| d.parse::<i64>())
        .map_err(|_| "Days are a number.")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let list = List {
        made: now,
        until: now + days.clamp(1, 400) * 86_400,
        relays,
    };
    list.sign(&key)
        .map(|t| t.trim_end().to_owned())
        .map_err(|e| e.to_string())
}

/// Opens the relay to everybody by asking three things, or shows how it is.
fn public() -> u8 {
    let rest: Vec<String> = std::env::args().skip(2).collect();
    let word = |i: usize| rest.get(i).map(String::as_str).unwrap_or_default();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    let dir = data_dir();
    let ask = |method: &str, path: &str, body: serde_json::Value| {
        rt.block_on(control::ask(&dir, method, path, &body))
    };
    let done = |said: Result<serde_json::Value, String>, what: &str| match said {
        Ok(_) => {
            println!("{what}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    };
    match word(0) {
        "" => {}
        "close" => {
            return done(
                ask("POST", "/public", json!({"closed": true})),
                "It takes no new servers. Those it knows go on. Again: wittyrelay public open",
            );
        }
        "open" => {
            return done(
                ask("POST", "/public", json!({"closed": false})),
                "It takes new servers.",
            );
        }
        "stop" => {
            return done(
                ask("POST", "/public", json!({"stopped": true})),
                "Everything is cut off. Again: wittyrelay public start",
            );
        }
        "start" => {
            return done(
                ask("POST", "/public", json!({"stopped": false})),
                "It serves everybody again.",
            );
        }
        "off" => {
            return done(
                ask("POST", "/public", json!({"on": false})),
                "It is no longer a public relay. Relay codes still work.",
            );
        }
        "say" => {
            return done(
                ask("POST", "/public", json!({"message": rest[1..].join(" ")})),
                "Servers show it when they next ask, within a quarter of an hour.",
            );
        }
        "block" | "unblock" if !word(1).is_empty() => {
            let again = word(0) == "unblock";
            return done(
                ask("POST", "/block", json!({"who": word(1), "again": again})),
                if again {
                    "Served again."
                } else {
                    "Cut off, and kept out."
                },
            );
        }
        _ => {
            eprintln!(
                "Say one of: wittyrelay public [close|open|stop|start|off|say <words>|block <ID or address>|unblock <ID or address>]"
            );
            return 2;
        }
    }
    let now = match ask("GET", "/public", json!({})) {
        Ok(now) => now,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if now["set"]["on"] != true {
        println!(
            "\nThis makes the relay one for everybody: people reach their own servers through it, without a code from you.\n\
             It holds itself to an amount a month, so it can't run up a bill by itself.\n"
        );
        let found = now["places"][0].as_str().unwrap_or_default();
        let (Some(name), Some(contact), Some(address)) = (
            question("The name people see: "),
            question(
                "Where they can write to you, also about misuse (an e-mail address or a page): ",
            ),
            question(&if found.is_empty() {
                "This computer's public address or name: ".to_owned()
            } else {
                format!("This computer's public address or name [{found}]: ")
            }),
        ) else {
            return 1;
        };
        let new = json!({"on": true, "name": name, "contact": contact, "address": address});
        if let Err(e) = ask("POST", "/public", new) {
            eprintln!("{e}");
            return 1;
        }
        loop {
            let Some(password) =
                secret("A password for its page (10 letters or more; it isn't shown): ")
            else {
                return 1;
            };
            match ask("POST", "/admin-password", json!({"password": password})) {
                Ok(_) => break,
                Err(e) => eprintln!("{e}"),
            }
        }
    }
    // A new address takes a moment to be looked up.
    std::thread::sleep(Duration::from_secs(1));
    let now = ask("GET", "/public", json!({})).unwrap_or(now);
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    println!("\n{}: a relay for everybody.", text(&now["set"]["name"]));
    println!(
        "Servers now: {}. Passed on this month: {:.1} of {} GB.",
        now["servers"],
        now["so_far"]["bytes"].as_f64().unwrap_or(0.0) / 1e9,
        now["set"]["totalGb"]
    );
    for alarm in now["alarms"].as_array().into_iter().flatten() {
        println!("- {}", text(alarm));
    }
    println!(
        "\nIts public code, for WittyMediaServer's page \"Away from home\":\n\n{}\n",
        text(&now["code"])
    );
    let place = text(&now["places"][0]);
    println!("Everybody can see how it is at http://{place}/");
    println!(
        "Your own page, with the amounts, costs and switches: on your own computer type\n\n    ssh -L 8081:127.0.0.1:8081 root@{place}\n\nand open http://localhost:8081/public in its browser.\n"
    );
    0
}

fn question(text: &str) -> Option<String> {
    use std::io::Write;
    print!("{text}");
    std::io::stdout().flush().ok()?;
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(n) if n > 0 => Some(line.trim().to_owned()),
        _ => None,
    }
}

/// A question whose answer isn't shown while it is typed.
fn secret(text: &str) -> Option<String> {
    let echo = |on: &str| {
        let _ = std::process::Command::new("stty").arg(on).status();
    };
    let hide = cfg!(unix) && std::io::stdin().is_terminal();
    if hide {
        echo("-echo");
    }
    let said = question(text);
    if hide {
        echo("echo");
        println!();
    }
    said
}

/// Docker's health check: GET /readyz on the health port of this machine.
fn health_check() -> u8 {
    let addr = std::env::var("WITTYRELAY_HTTP")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| Config::default().http);
    let Some((mut host, port)) = config::split_host_port(&addr) else {
        return 1;
    };
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        host = "127.0.0.1".into();
    }
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async move {
        let go = async {
            let mut s = tokio::net::TcpStream::connect(&target).await.ok()?;
            s.write_all(
                format!("GET /readyz HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .ok()?;
            let mut buf = vec![0u8; 64];
            let n = s.read(&mut buf).await.ok()?;
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            head.starts_with("HTTP/1.1 200").then_some(())
        };
        match tokio::time::timeout(Duration::from_secs(3), go).await {
            Ok(Some(())) => 0,
            _ => 1,
        }
    })
}

/// Sets the admin page's password from standard input:
/// `docker compose exec -T wittyrelay wittyrelay admin-password <<< 'a new password'`
fn admin_password() -> u8 {
    let dir = match config::load() {
        Ok(c) => c.data_dir,
        Err(_) => std::env::var("WITTYRELAY_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| Config::default().data_dir),
    };
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("New admin password (shown as you type; or pipe it in): ");
    }
    let mut raw = Vec::new();
    if let Err(e) = stdin.lock().take(4096).read_until_newline(&mut raw) {
        eprintln!("{e}");
        return 1;
    }
    let line = String::from_utf8_lossy(&raw).to_string();
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    let msg = admin::auth::check_new_password(&pw, &pw);
    if !msg.is_empty() {
        eprintln!("{msg}");
        return 1;
    }
    if let Err(e) = admin::auth::set_password(&dir, &pw) {
        eprintln!("the password couldn't be kept: {e}");
        return 1;
    }
    println!("The admin password is set. Sign in on the admin page.");
    0
}

trait ReadLine {
    fn read_until_newline(&mut self, out: &mut Vec<u8>) -> std::io::Result<()>;
}

impl<R: Read> ReadLine for std::io::Take<R> {
    fn read_until_newline(&mut self, out: &mut Vec<u8>) -> std::io::Result<()> {
        let mut b = [0u8; 1];
        while self.read(&mut b)? == 1 {
            out.push(b[0]);
            if b[0] == b'\n' {
                break;
            }
        }
        Ok(())
    }
}

fn run() -> u8 {
    let (cfg, load_err) = match config::load() {
        Ok(c) => (c, None),
        Err((c, e)) => (c, Some(e)),
    };
    let ring = Arc::new(LogRing::new(50));
    let log = Logger::stdout(Level::of(&cfg.log_level), ring);
    if let Some(e) = load_err {
        log.error("the configuration isn't usable", &[("err", &e)]);
        return 2;
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            log.error("no runtime", &[("err", &e.to_string())]);
            return 1;
        }
    };
    rt.block_on(serve(cfg, log))
}

async fn serve(mut cfg: Config, log: Logger) -> u8 {
    cfg.for_everybody = true;
    let key = match load_key(&cfg.data_dir) {
        Ok(k) => k,
        Err(e) => {
            log.error(
                "the relay's key couldn't be read or made",
                &[("dir", &cfg.data_dir), ("err", &e)],
            );
            return 1;
        }
    };
    let relay = match Relay::start(cfg.clone(), key, log.clone()) {
        Ok(r) => r,
        Err(e) => {
            log.error("the relay couldn't start", &[("err", &e)]);
            return 1;
        }
    };
    let stop = Arc::new(Notify::new());
    let mut tasks = vec![];
    {
        let (core, stop, log) = (relay.core.clone(), stop.clone(), log.clone());
        tasks.push(tokio::spawn(async move {
            if let Err(e) = control::run(core, stop).await {
                log.error(
                    "the command line can't reach this relay",
                    &[("err", &e.to_string())],
                );
            }
        }));
    }
    // Started by hand, in a window: the code is what the person is waiting for.
    if std::io::stdout().is_terminal() {
        let core = relay.core.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if core.registry.codes.list().is_empty() {
                let _ = core.registry.codes.make("", wittyrelay::codes::SERVERS);
            }
            match core.code(None) {
                Ok((_, code)) => show_code(&code),
                Err(e) => println!("{e}"),
            }
        });
    }
    if !cfg.http.is_empty() {
        match httpd::bind(&cfg.http).await {
            Ok(l) => {
                let h = http::handler(relay.core.clone());
                tasks.push(tokio::spawn(httpd::serve(l, h, 8 << 10, stop.clone())));
            }
            Err(e) => log.error("health and metrics stopped", &[("err", &e.to_string())]),
        }
    }
    if !cfg.state.is_empty() {
        match httpd::bind(&cfg.state).await {
            Ok(l) => {
                let h = wittyrelay::state::handler(relay.core.clone());
                tasks.push(tokio::spawn(httpd::serve(l, h, 1 << 10, stop.clone())));
            }
            Err(e) => log.warn(
                "the page everybody may see can't be served",
                &[("err", &e.to_string())],
            ),
        }
    }
    let mut admin_page: Option<Arc<admin::Server>> = None;
    if !cfg.admin.listen.is_empty() {
        let (path, _) = config::config_path();
        let opts = admin::Options::new(cfg.clone(), path, cfg.data_dir.clone(), log.clone());
        let a = match admin::Server::new(Arc::new(relay.clone()), opts) {
            Ok(a) => a,
            Err(e) => {
                log.error("the admin page couldn't start", &[("err", &e)]);
                return 1;
            }
        };
        tasks.push(tokio::spawn(a.clone().run(stop.clone())));
        admin_page = Some(a.clone());
        match httpd::bind(&cfg.admin.listen).await {
            Ok(l) => tasks.push(tokio::spawn(httpd::serve(
                l,
                a.http_handler(),
                16 << 10,
                stop.clone(),
            ))),
            Err(e) => log.error("the admin page stopped", &[("err", &e.to_string())]),
        }
        log.info("admin page", &[("listen", &cfg.admin.listen)]);
        let tok = a.setup_token();
        if !tok.is_empty() {
            // Straight to the log, past the level and the page's own list of warnings.
            log.always(
                "admin page: no password yet. Open it and set one with this setup token",
                &[("setup token", &tok), ("or", "wittyrelay admin-password")],
            );
        }
    } else {
        log.info("admin page off; set WITTYRELAY_ADMIN to turn it on", &[]);
    }
    // SIGHUP (Unix) reads the configuration again: limits, keys, name and note
    // apply to what comes next, and what is open keeps what it began with.
    wait_for_signal(|| match config::load() {
        Ok(c) => match relay.core.apply(&c) {
            Ok(now) => {
                log.set_level(Level::of(&now.log_level));
                if let Some(a) = &admin_page {
                    a.set_running((*now).clone());
                }
            }
            Err(e) => log.error("the configuration wasn't applied", &[("err", &e)]),
        },
        Err((_, e)) => log.error(
            "the configuration isn't usable; the relay keeps what it runs with",
            &[("err", &e)],
        ),
    })
    .await;
    log.info("stopping", &[]);
    // Notify wakes only tasks already waiting: ask until every one has gone.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.iter().any(|t| !t.is_finished()) {
            stop.notify_waiters();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), relay.close()).await;
    0
}

#[cfg(unix)]
async fn wait_for_signal(mut reload: impl FnMut()) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut a), Ok(mut b), Ok(mut h)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    loop {
        tokio::select! {
            _ = a.recv() => return,
            _ = b.recv() => return,
            _ = h.recv() => reload(),
        }
    }
}

/// Windows has no SIGTERM: Ctrl-C, Ctrl-Break, the console window closing, and the machine logging
/// off or shutting down all stop the relay the same careful way.
#[cfg(windows)]
async fn wait_for_signal(_reload: impl FnMut()) {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (Ok(mut a), Ok(mut b), Ok(mut c), Ok(mut d), Ok(mut e)) = (
        ctrl_c(),
        ctrl_break(),
        ctrl_close(),
        ctrl_logoff(),
        ctrl_shutdown(),
    ) else {
        return;
    };
    tokio::select! {
        _ = a.recv() => {}, _ = b.recv() => {}, _ = c.recv() => {}, _ = d.recv() => {}, _ = e.recv() => {},
    }
}

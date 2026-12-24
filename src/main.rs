// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! wittyrelay            run (configured by file and environment: see README)
//! wittyrelay key        print a new access key for a server
//! wittyrelay id         print the relay's ID (making its key if there is none)
//! wittyrelay health     exit 0 if the relay on this machine answers (for Docker)
//! wittyrelay admin-password   set the admin page's password, read from standard input
//! wittyrelay version

use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use wittyrelay::VERSION;
use wittyrelay::admin;
use wittyrelay::config::{self, Config};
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
        "key" => {
            let mut b = [0u8; 24];
            wittyrelay::util::fill_random(&mut b);
            println!(
                "{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
            );
            0
        }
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
                "wittyrelay [key|id|health|admin-password|version]: see README.md for the configuration"
            );
            0
        }
        _ => {
            eprintln!("unknown command {name:?}");
            2
        }
    }
}

/// Docker's health check: GET /readyz on the health port of this machine.
fn health_check() -> u8 {
    let addr = std::env::var("WITTYRELAY_HTTP")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ":8080".into());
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

async fn serve(cfg: Config, log: Logger) -> u8 {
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
    if let Some(new) = &cfg.new_key {
        log.always(
            "a new access key, to give your servers with the relay's address (kept in access.key in the data folder)",
            &[("key", new)],
        );
    }
    let relay = match Relay::start(cfg.clone(), key, log.clone()) {
        Ok(r) => r,
        Err(e) => {
            log.error("the relay couldn't start", &[("err", &e)]);
            return 1;
        }
    };
    for a in relay.addrs() {
        log.info(
            "relay address, for a server's Settings → Remote access → Advanced and other ways in → Private connections → Your own WittyRelay",
            &[("address", &a)],
        );
    }
    let stop = Arc::new(Notify::new());
    let mut tasks = vec![];
    if !cfg.http.is_empty() {
        match httpd::bind(&cfg.http).await {
            Ok(l) => {
                let h = http::handler(relay.core.clone());
                tasks.push(tokio::spawn(httpd::serve(l, h, 8 << 10, stop.clone())));
            }
            Err(e) => log.error("health and metrics stopped", &[("err", &e.to_string())]),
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

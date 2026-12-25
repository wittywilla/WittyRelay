// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Serves the admin page over a made-up relay, for the browser test (e2e/) and
//! for working on the page. It is never built into the image.
//!
//! ```text
//! cargo run --example uidemo -- --listen 127.0.0.1:18081 --dir /tmp/uidemo
//! ```
//!
//! The setup token is "demo-setup-token" unless --token says otherwise.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;
use wittyrelay::admin::{Options, Server, fake::Fake};
use wittyrelay::config::{Config, load_with};
use wittyrelay::logring::{Level, LogRing, Logger};
use wittyrelay::util::Clock;

fn die(e: impl std::fmt::Display) -> ! {
    eprintln!("{e}");
    std::process::exit(1)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut listen = "127.0.0.1:18081".to_string();
    let mut dir = String::new();
    let mut token = "demo-setup-token".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let (k, inline) = match a.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (a, None),
        };
        let mut val = || {
            inline
                .clone()
                .or_else(|| args.next())
                .unwrap_or_else(|| die(format!("{k} needs a value")))
        };
        match k.trim_start_matches('-') {
            "listen" => listen = val(),
            "dir" => dir = val(),
            "token" => token = val(),
            _ => die(format!("unknown flag {k}")),
        }
    }
    if dir.is_empty() {
        dir = std::env::temp_dir()
            .join(format!("uidemo-{}", std::process::id()))
            .display()
            .to_string();
    }
    let cfg_path = PathBuf::from(&dir).join("wittyrelay.json");
    let mut cfg = Config::default();
    cfg.name = "Example family relay".into();
    cfg.note = "Run by Sam, for the family's servers.".into();
    cfg.keys = vec!["demo-access-key-never-shown-0001".into()];
    cfg.announce = vec![
        "/dns4/relay.example.com/udp/443/quic-v1".into(),
        "/dns4/relay.example.com/tcp/443/tls".into(),
    ];
    cfg.data_dir = dir.clone();
    cfg.admin.listen = listen.clone();
    if !cfg_path.exists() {
        let mut b = serde_json::to_vec_pretty(&cfg).unwrap();
        b.push(b'\n');
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&cfg_path, b)) {
            die(e);
        }
    }
    // WITTYRELAY_CONFIG points at the demo's file, as when run for real.
    let path_s = cfg_path.display().to_string();
    let get: Arc<dyn Fn(&str) -> Option<String> + Send + Sync> = Arc::new(move |k| {
        if k == "WITTYRELAY_CONFIG" {
            Some(path_s.clone())
        } else {
            std::env::var(k).ok()
        }
    });
    let load = {
        let get = get.clone();
        move || load_with(&*get, &|p| std::fs::read(p)).map_err(|(_, e)| e)
    };
    if let Ok(c) = load() {
        cfg = c; // what was saved on an earlier run
    }

    // Time is real, or a set time while the history is filled.
    let fixed: Arc<Mutex<Option<SystemTime>>> = Default::default();
    let f2 = fixed.clone();
    let now: Clock = Arc::new(move || f2.lock().unwrap().unwrap_or_else(SystemTime::now));

    let ring = Arc::new(LogRing::new(50));
    let log = Logger::stdout(Level::Info, ring);
    log.warn(
        "registration refused",
        &[("reason", "key"), ("from", "203.0.113.9")],
    );
    log.warn("admin sign-in: wrong password", &[("reason", "password")]);
    let src = Arc::new(Fake::with_clock(&cfg, now.clone()));
    let mut o = Options::new(cfg.clone(), cfg_path.clone(), dir.clone(), log);
    o.env = get.clone();
    o.load = Arc::new(load);
    o.setup_token = token;
    o.now = now;
    let a = Server::new(src, o).unwrap_or_else(|e| die(e));
    // Fill the graph's history at once, as if it had been up a while: the
    // clock walks through the last ten minutes, then runs as usual.
    let real = SystemTime::now();
    for i in (0..120u64).rev() {
        *fixed.lock().unwrap() = Some(real - Duration::from_secs(i * 5));
        a.sample();
    }
    *fixed.lock().unwrap() = None;
    let stop = Arc::new(Notify::new());
    tokio::spawn(a.clone().run(stop.clone()));
    let l = wittyrelay::httpd::bind(&listen)
        .await
        .unwrap_or_else(|e| die(e));
    println!("uidemo on http://{listen} (data in {dir})");
    wittyrelay::httpd::serve(l, a.http_handler(), wittyrelay::admin::MAX_FORM, stop).await;
}

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::auth::{self, MAX_SESSIONS, SESSION_IDLE, SESSION_MAX};
use super::fake::Fake;
use super::history::SAMPLE_EVERY;
use super::pages::*;
use super::*;
use crate::config::Config;
use crate::httpd::{Req, Resp, url_encode};
use crate::logring::{Level, LogRing};

// Secrets the page must never show, set in the configuration the tests use.
const SECRET_KEY: &str = "SECRET-ACCESS-KEY-0123456789";
const SECRET_METRICS: &str = "SECRET-METRICS-TOKEN-0123456789";
const SETUP_TOKEN: &str = "SECRET-SETUP-TOKEN-0123456789";
const PASSWORD: &str = "a long test password";

struct Harness {
    s: Arc<Server>,
    dir: tempfile::TempDir,
    path: PathBuf,
    env: Arc<Mutex<HashMap<String, String>>>,
    clock: Arc<Mutex<SystemTime>>,
    log: Logger,
}

fn start() -> SystemTime {
    // 2026-11-23 12:00:00 UTC
    UNIX_EPOCH + Duration::from_secs(1_795_435_200)
}

impl Harness {
    fn new() -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wittyrelay.json");
        let mut cfg = Config::default();
        cfg.keys = vec![SECRET_KEY.into()];
        cfg.metrics_token = SECRET_METRICS.into();
        cfg.data_dir = dir.path().display().to_string();
        cfg.admin.listen = "127.0.0.1:0".into();
        cfg.admin.hosts = vec!["relay-admin.example.com".into()];
        std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let clock = Arc::new(Mutex::new(start()));
        let c2 = clock.clone();
        let now: Clock = Arc::new(move || *c2.lock().unwrap());
        let env: Arc<Mutex<HashMap<String, String>>> = Default::default();
        let e2 = env.clone();
        let p2 = path.clone();
        let load = move || -> Result<Config, String> {
            let b = std::fs::read(&p2).map_err(|e| e.to_string())?;
            let c: Config = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
            c.check()?;
            Ok(c)
        };
        let src = Fake::with_clock(&cfg, now.clone());
        let log = Logger::discard(Arc::new(LogRing::new(10))).with_clock(now.clone());
        let o = Options {
            config: cfg.clone(),
            config_path: path.clone(),
            env: Arc::new(move |k| e2.lock().unwrap().get(k).cloned()),
            data_dir: dir.path().display().to_string(),
            log: log.clone(),
            now,
            load: Arc::new(load),
            setup_token: SETUP_TOKEN.into(),
        };
        let s = Server::new(Arc::new(src), o).unwrap();
        Harness {
            s,
            dir,
            path,
            env,
            clock,
            log,
        }
    }

    fn add(&self, d: Duration) {
        *self.clock.lock().unwrap() += d;
    }

    async fn do_(&self, r: R) -> Resp {
        let mut q = Req::new(r.method, &r.path);
        if let Some(f) = &r.form {
            let body: Vec<String> = f
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect();
            q.body = bytes::Bytes::from(body.join("&"));
            q.headers.push((
                "content-type".into(),
                "application/x-www-form-urlencoded".into(),
            ));
        }
        for (k, v) in &r.header {
            if k.eq_ignore_ascii_case("host") {
                q.host = v.to_string();
            } else {
                q.headers.push((k.to_lowercase(), v.to_string()));
            }
        }
        if !r.cookies.is_empty() {
            let c: Vec<String> = r.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
            q.headers.push(("cookie".into(), c.join("; ")));
        }
        self.s.handle(q).await
    }

    /// Gets the sign-in forms' CSRF cookie.
    async fn pre(&self, path: &str) -> String {
        let res = self.do_(R::get(path)).await;
        assert_eq!(res.status, 200, "GET {path}");
        let v = cookie(&res, COOKIE_PRE);
        assert!(!v.is_empty(), "GET {path} set no {COOKIE_PRE}");
        v
    }

    /// Sets the password and returns the session cookie and its CSRF token.
    async fn setup(&self) -> (String, String) {
        let pre = self.pre("/setup").await;
        let res = self
            .do_(R::post("/setup").cookie(COOKIE_PRE, &pre).form(&[
                ("csrf", &pre),
                ("token", SETUP_TOKEN),
                ("password", PASSWORD),
                ("again", PASSWORD),
            ]))
            .await;
        assert!(
            res.status == 303 && res.header("location") == "/connect?welcome=1",
            "setup: {} {}",
            res.status,
            res.text_body()
        );
        self.session(&res)
    }

    fn session(&self, res: &Resp) -> (String, String) {
        let tok = cookie(res, COOKIE_SESSION);
        let sess = self.s.sess.get(&tok).expect("no session");
        (tok, sess.csrf)
    }

    async fn login(&self, pw: &str) -> Resp {
        let pre = self.pre("/login").await;
        self.do_(
            R::post("/login")
                .cookie(COOKIE_PRE, &pre)
                .form(&[("csrf", &pre), ("password", pw)]),
        )
        .await
    }

    async fn get(&self, path: &str, tok: &str) -> Resp {
        self.do_(R::get(path).cookie(COOKIE_SESSION, tok)).await
    }
}

#[derive(Clone)]
struct R {
    method: &'static str,
    path: String,
    form: Option<Vec<(String, String)>>,
    cookies: Vec<(String, String)>,
    header: Vec<(String, String)>,
}

impl R {
    fn new(method: &'static str, path: &str) -> R {
        R {
            method,
            path: path.to_string(),
            form: None,
            cookies: vec![],
            header: vec![],
        }
    }
    fn get(path: &str) -> R {
        R::new("GET", path)
    }
    fn post(path: &str) -> R {
        R::new("POST", path)
    }
    fn form(mut self, f: &[(&str, &str)]) -> R {
        self.form = Some(
            f.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        self
    }
    fn cookie(mut self, k: &str, v: &str) -> R {
        self.cookies.push((k.into(), v.into()));
        self
    }
    fn header(mut self, k: &str, v: &str) -> R {
        self.header.push((k.into(), v.into()));
        self
    }
}

fn cookie(res: &Resp, name: &str) -> String {
    for (k, v) in &res.headers {
        if k == "set-cookie"
            && let Some(rest) = v.strip_prefix(&format!("{name}="))
        {
            return rest.split(';').next().unwrap_or("").to_string();
        }
    }
    String::new()
}

fn set_cookie_line(res: &Resp, name: &str) -> String {
    res.headers
        .iter()
        .find(|(k, v)| k == "set-cookie" && v.starts_with(&format!("{name}=")))
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

fn with(form: &[(&str, &str)], extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = form
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for (k, v) in extra {
        out.retain(|(n, _)| n != k);
        out.push((k.to_string(), v.to_string()));
    }
    out
}

fn pairs(f: &[(String, String)]) -> Vec<(&str, &str)> {
    f.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

// Every page and the API need a session; every POST needs its CSRF token and
// a same-site origin as well.
#[tokio::test]
async fn every_endpoint_needs_auth() {
    let hz = Harness::new();
    let (tok, csrf) = hz.setup().await;

    let long = "made-up-but-long-enough-to-count-as-a-token";
    for p in ["/status", "/health", "/connect", "/settings", "/api/status"] {
        for c in [
            None,
            Some((COOKIE_SESSION, "made-up")),
            Some((COOKIE_PRE, long)),
        ] {
            let mut r = R::get(p);
            if let Some((k, v)) = c {
                r = r.cookie(k, v);
            }
            let res = hz.do_(r).await;
            if p == "/api/status" {
                assert_eq!(res.status, 401, "GET {p} with {c:?}");
                continue;
            }
            assert!(
                res.status == 303 && res.header("location") == "/login",
                "GET {p} with {c:?}: {} {}",
                res.status,
                res.header("location")
            );
        }
        let res = hz.get(p, &tok).await;
        assert_eq!(res.status, 200, "GET {p} signed in");
    }

    let new = "another long password";
    let posts: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("/settings", vec![("kbps", "7000")]),
        (
            "/password",
            vec![("current", PASSWORD), ("password", new), ("again", new)],
        ),
        ("/logout", vec![]),
    ];
    for (p, form) in posts {
        let good = with(&form, &[("csrf", &csrf)]);
        let cases: Vec<(&str, R, u16)> = vec![
            ("no session", R::post(p).form(&pairs(&good)), 401),
            (
                "made-up session",
                R::post(p).form(&pairs(&good)).cookie(COOKIE_SESSION, "x"),
                401,
            ),
            (
                "no csrf",
                R::post(p).form(&form).cookie(COOKIE_SESSION, &tok),
                403,
            ),
            (
                "wrong csrf",
                R::post(p)
                    .form(&pairs(&with(&form, &[("csrf", "nope")])))
                    .cookie(COOKIE_SESSION, &tok),
                403,
            ),
            (
                "other origin",
                R::post(p)
                    .form(&pairs(&good))
                    .cookie(COOKIE_SESSION, &tok)
                    .header("Origin", "https://evil.example"),
                403,
            ),
            (
                "cross-site",
                R::post(p)
                    .form(&pairs(&good))
                    .cookie(COOKIE_SESSION, &tok)
                    .header("Sec-Fetch-Site", "cross-site"),
                403,
            ),
            (
                "null origin",
                R::post(p)
                    .form(&pairs(&good))
                    .cookie(COOKIE_SESSION, &tok)
                    .header("Origin", "null"),
                403,
            ),
        ];
        for (name, r, want) in cases {
            let res = hz.do_(r).await;
            assert_eq!(res.status, want, "POST {p}, {name}");
        }
    }
    // And with everything right: settings, then sign out.
    let res = hz
        .do_(
            R::post("/settings")
                .cookie(COOKIE_SESSION, &tok)
                .header("Origin", "http://127.0.0.1:8081")
                .header("Sec-Fetch-Site", "same-origin")
                .form(&[("csrf", &csrf), ("kbps", "7000")]),
        )
        .await;
    assert_eq!(res.status, 303, "POST /settings: {}", res.text_body());
    let res = hz
        .do_(
            R::post("/logout")
                .cookie(COOKIE_SESSION, &tok)
                .form(&[("csrf", &csrf)]),
        )
        .await;
    assert!(
        res.status == 303 && hz.s.sess.get(&tok).is_none(),
        "logout: {}",
        res.status
    );
    assert_eq!(hz.get("/status", &tok).await.status, 303);
}

#[tokio::test]
async fn public_endpoints() {
    let hz = Harness::new();
    for p in [
        "/assets/app.css",
        "/assets/app.js",
        "/assets/icon.svg",
        "/setup",
    ] {
        assert_eq!(hz.do_(R::get(p)).await.status, 200, "GET {p}");
    }
    for p in [
        "/assets/",
        "/assets/nope.js",
        "/nope",
        "/layout.html",
        "/web/layout.html",
        "/assets/../layout.html",
    ] {
        let s = hz.do_(R::get(p)).await.status;
        assert!(s == 404 || s == 307, "GET {p}: {s}");
    }
    // Before a password: everything leads to setup, and login does too.
    for p in ["/", "/login", "/status"] {
        let res = hz.do_(R::get(p)).await;
        assert!(
            res.status == 303 && res.header("location") == "/setup",
            "GET {p} before setup: {} {}",
            res.status,
            res.header("location")
        );
    }
    assert_eq!(hz.do_(R::new("PUT", "/settings")).await.status, 405);
}

#[tokio::test]
async fn setup() {
    let hz = Harness::new();
    let pre = hz.pre("/setup").await;
    let post = |f: Vec<(&str, String)>, c: bool| {
        let mut r = R::post("/setup");
        r.form = Some(f.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        if c {
            r = r.cookie(COOKIE_PRE, &pre);
        }
        r
    };
    let p = PASSWORD.to_string();
    let f = |csrf: &str, tok: &str, pw: &str, again: &str| {
        vec![
            ("csrf", csrf.to_string()),
            ("token", tok.to_string()),
            ("password", pw.to_string()),
            ("again", again.to_string()),
        ]
    };
    assert_eq!(
        hz.do_(post(f(&pre, SETUP_TOKEN, &p, &p), false))
            .await
            .status,
        403,
        "no CSRF cookie"
    );
    assert_eq!(
        hz.do_(post(f("other", SETUP_TOKEN, &p, &p), true))
            .await
            .status,
        403,
        "CSRF field not the cookie"
    );
    assert_eq!(
        hz.do_(post(f(&pre, "wrong", &p, &p), true)).await.status,
        401,
        "wrong token"
    );
    assert_eq!(
        hz.do_(post(f(&pre, SETUP_TOKEN, "short", "short"), true))
            .await
            .status,
        422,
        "short password"
    );
    assert_eq!(
        hz.do_(post(f(&pre, SETUP_TOKEN, &p, &format!("{p}x")), true))
            .await
            .status,
        422,
        "passwords differ"
    );
    hz.setup().await;
    assert_eq!(
        hz.s.setup_token(),
        "",
        "the setup token still works after setup"
    );
    let b =
        std::fs::read_to_string(auth::password_path(&hz.dir.path().display().to_string())).unwrap();
    assert!(
        b.contains("$argon2id$") && !b.contains(PASSWORD),
        "admin.json: {b}"
    );
    // The token can't set the password again.
    let a = "an attacker's password";
    let res = hz.do_(post(f(&pre, SETUP_TOKEN, a, a), true)).await;
    assert!(
        res.status == 303 && res.header("location") == "/login",
        "setup again: {}",
        res.status
    );
    assert_eq!(
        hz.do_(R::get("/setup")).await.status,
        303,
        "GET /setup after setup"
    );
}

#[tokio::test]
async fn login_and_rate_limit() {
    let hz = Harness::new();
    hz.setup().await;
    let res = hz.login(PASSWORD).await;
    assert!(
        res.status == 303 && !cookie(&res, COOKIE_SESSION).is_empty(),
        "right password: {}",
        res.status
    );
    for i in 0..5u8 {
        let res = hz
            .login(&format!("wrong password {}", (b'a' + i) as char))
            .await;
        assert_eq!(res.status, 401, "wrong password {i}");
    }
    let res = hz.login(PASSWORD).await;
    assert!(
        res.status == 429 && cookie(&res, COOKIE_SESSION).is_empty(),
        "after 5 wrong tries, the right one: {}",
        res.status
    );
    hz.add(Duration::from_secs(16 * 60));
    assert_eq!(hz.login(PASSWORD).await.status, 303, "after the wait");
    // The session cookie is Secure, HttpOnly, SameSite=Strict and __Host-.
    let res = hz.login(PASSWORD).await;
    let c = set_cookie_line(&res, COOKIE_SESSION);
    assert!(
        c.contains("; Secure")
            && c.contains("; HttpOnly")
            && c.contains("; SameSite=Strict")
            && c.contains("; Path=/")
            && !c.contains("Domain"),
        "session cookie: {c}"
    );
    // Without a CSRF cookie, no sign-in.
    let r = hz
        .do_(R::post("/login").form(&[("csrf", "x"), ("password", PASSWORD)]))
        .await;
    assert_eq!(r.status, 403, "login without CSRF");
}

#[tokio::test]
async fn login_only_where_the_cookie_will_be_kept() {
    let hz = Harness::new();
    hz.setup().await;
    let pre = hz.pre("/login").await;
    let res = hz
        .do_(
            R::post("/login")
                .cookie(COOKIE_PRE, &pre)
                .header("Host", "192.168.1.20:8081")
                .form(&[("csrf", &pre), ("password", PASSWORD)]),
        )
        .await;
    assert_eq!(res.status, 403, "plain HTTP from the LAN");
    let res = hz
        .do_(
            R::post("/login")
                .cookie(COOKIE_PRE, &pre)
                .header("Host", "relay-admin.example.com")
                .header("X-Forwarded-Proto", "https")
                .form(&[("csrf", &pre), ("password", PASSWORD)]),
        )
        .await;
    assert_eq!(res.status, 303, "behind an HTTPS proxy");
}

#[tokio::test]
async fn host_check() {
    let hz = Harness::new();
    for (host, want) in [
        ("localhost:8081", 303),
        ("127.0.0.1:8081", 303),
        ("[::1]:8081", 303),
        ("10.0.0.5:8081", 303),
        ("relay-admin.example.com", 303),
        ("evil.example:8081", 421),
        ("localhost.evil.example", 421),
    ] {
        let res = hz.do_(R::get("/").header("Host", host)).await;
        assert_eq!(res.status, want, "Host {host}");
    }
}

#[tokio::test]
async fn headers() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    for p in [
        "/status",
        "/setup",
        "/login",
        "/assets/app.js",
        "/api/status",
        "/nope",
    ] {
        let res = hz.get(p, &tok).await;
        let csp = res.header("content-security-policy");
        assert!(
            csp.contains("default-src 'none'")
                && csp.contains("script-src 'self'")
                && !csp.contains("unsafe")
                && csp.contains("frame-ancestors 'none'"),
            "{p} CSP: {csp:?}"
        );
        assert!(
            res.header("x-content-type-options") == "nosniff"
                && res.header("x-frame-options") == "DENY"
                && !res.header("referrer-policy").is_empty(),
            "{p} headers: {:?}",
            res.headers
        );
        assert!(
            p.starts_with("/assets/") || res.header("cache-control") == "no-store",
            "{p} Cache-Control: {:?}",
            res.header("cache-control")
        );
    }
}

// Nothing secret, and nothing about who uses the relay, on any page.
#[tokio::test]
async fn no_secrets_on_any_page() {
    let hz = Harness::new();
    hz.log.warn(
        "registration refused",
        &[
            ("reason", "key"),
            ("key", SECRET_KEY),
            ("from", "203.0.113.9"),
        ],
    );
    let mut pages = vec![];
    for p in ["/setup", "/login"] {
        pages.push(hz.do_(R::get(p)).await.text_body());
    }
    let (tok, _) = hz.setup().await;
    for p in ["/status", "/health", "/connect", "/settings", "/api/status"] {
        pages.push(hz.get(p, &tok).await.text_body());
    }
    for (i, body) in pages.iter().enumerate() {
        for s in [
            SECRET_KEY,
            SECRET_METRICS,
            SETUP_TOKEN,
            PASSWORD,
            "203.0.113.9",
            "$argon2id",
        ] {
            assert!(!body.contains(s), "page {i} shows {s:?}");
        }
    }
    assert!(
        pages[2].contains("srv-1c9e4a") && pages[3].contains("registration refused"),
        "the pages don't show what they should"
    );
}

#[tokio::test]
async fn settings() {
    let hz = Harness::new();
    let (tok, csrf) = hz.setup().await;
    hz.env
        .lock()
        .unwrap()
        .insert("WITTYRELAY_CIRCUITS".into(), "8".into());
    let post = |f: &[(&str, &str)]| {
        let f = with(f, &[("csrf", &csrf)]);
        R::post("/settings")
            .cookie(COOKIE_SESSION, &tok)
            .form(&pairs(&f))
    };
    // Locked by the environment: shown, not editable.
    let page = hz.get("/settings", &tok).await.text_body();
    assert!(
        page.contains("WITTYRELAY_CIRCUITS"),
        "the settings page doesn't say circuits is set in the environment"
    );
    let res = hz
        .do_(post(&[
            ("kbps", "6000"),
            ("circuits", "99"),
            ("logLevel", "debug"),
            ("name", "Our relay"),
        ]))
        .await;
    assert!(
        res.status == 303 && res.header("location") == "/settings?saved=now",
        "save: {} {}",
        res.status,
        res.text_body()
    );
    let b = std::fs::read(&hz.path).unwrap();
    let saved: Config = serde_json::from_slice(&b).unwrap();
    assert!(
        saved.limits.kbps == 6000
            && saved.name == "Our relay"
            && saved.limits.circuits == 8
            && saved.keys.len() == 1,
        "saved: {}",
        String::from_utf8_lossy(&b)
    );
    assert_eq!(
        hz.log.level(),
        Level::Debug,
        "the log level didn't change at once"
    );
    assert_eq!(
        hz.s.cfg().limits.kbps,
        6000,
        "a saved limit isn't what the relay runs with now"
    );
    let page = hz.get("/settings?saved=now", &tok).await.text_body();
    assert!(
        page.contains("Saved and applied") && !page.contains("SIGHUP"),
        "a limit saved from the page is applied at once, with no notice of a waiting change"
    );
    let long = "x".repeat(61);
    let bads: Vec<Vec<(&str, &str)>> = vec![
        vec![("kbps", "50")],
        vec![("kbps", "lots")],
        vec![("servers", "0")],
        vec![("logLevel", "loud")],
        vec![("name", long.as_str())],
    ];
    for bad in bads {
        let res = hz.do_(post(&bad)).await;
        assert_eq!(res.status, 422, "{bad:?}");
    }
    assert_eq!(
        std::fs::read(&hz.path).unwrap(),
        b,
        "a refused save changed the file"
    );
}

/// A change made to the file by hand waits for SIGHUP or a restart, and the page says so.
#[tokio::test]
async fn a_change_made_by_hand_waits_for_a_reload() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    let mut by_hand: Config = serde_json::from_slice(&std::fs::read(&hz.path).unwrap()).unwrap();
    by_hand.limits.kbps = 7000;
    std::fs::write(&hz.path, serde_json::to_vec(&by_hand).unwrap()).unwrap();
    let page = hz.get("/settings", &tok).await.text_body();
    assert!(page.contains("SIGHUP"), "no notice of a change waiting");
    // What the main program does on SIGHUP.
    hz.s.set_running(by_hand);
    let page = hz.get("/settings", &tok).await.text_body();
    assert!(
        !page.contains("SIGHUP"),
        "the notice stayed after the reload"
    );
}

#[tokio::test]
async fn settings_file_read_only() {
    let hz = Harness::new();
    let (tok, csrf) = hz.setup().await;
    hz.s.o.lock().unwrap().config_path = hz.path.join("cannot-be-a-file-under-a-file.json");
    let res = hz
        .do_(
            R::post("/settings")
                .cookie(COOKIE_SESSION, &tok)
                .form(&[("csrf", &csrf), ("kbps", "6000")]),
        )
        .await;
    assert!(
        res.status == 409 || res.status == 422,
        "unwritable file: {}",
        res.status
    );
}

#[tokio::test]
async fn password_change_signs_out_others() {
    let hz = Harness::new();
    let (tok, csrf) = hz.setup().await;
    let other = cookie(&hz.login(PASSWORD).await, COOKIE_SESSION);
    let post = |cur: &str, pw: &str| {
        R::post("/password").cookie(COOKIE_SESSION, &tok).form(&[
            ("csrf", &csrf),
            ("current", cur),
            ("password", pw),
            ("again", pw),
        ])
    };
    assert_eq!(
        hz.do_(post("not it", "a new long password")).await.status,
        401,
        "wrong current"
    );
    assert_eq!(
        hz.do_(post(PASSWORD, "short")).await.status,
        422,
        "short new"
    );
    assert_eq!(
        hz.do_(post(PASSWORD, "a new long password")).await.status,
        303,
        "change"
    );
    assert!(
        hz.s.sess.get(&other).is_none() && hz.s.sess.get(&tok).is_some(),
        "other sessions should end, this one stay"
    );
    assert_eq!(hz.login(PASSWORD).await.status, 401, "old password");
    assert_eq!(
        hz.login("a new long password").await.status,
        303,
        "new password"
    );
}

#[tokio::test]
async fn sessions_expire() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    hz.add(SESSION_IDLE - Duration::from_secs(60));
    assert!(hz.s.sess.get(&tok).is_some(), "ended before the idle time");
    hz.add(SESSION_IDLE + Duration::from_secs(1));
    assert!(
        hz.s.sess.get(&tok).is_none(),
        "still there after the idle time"
    );
    let tok = cookie(&hz.login(PASSWORD).await, COOKIE_SESSION);
    for _ in 0..(SESSION_MAX.as_secs() / (SESSION_IDLE.as_secs() / 2) + 1) {
        hz.add(SESSION_IDLE / 2);
        hz.s.sess.get(&tok);
    }
    assert!(
        hz.s.sess.get(&tok).is_none(),
        "still there after the longest a session lasts"
    );
    for _ in 0..MAX_SESSIONS + 5 {
        hz.s.sess.start();
    }
    let n = hz.s.sess.m.lock().unwrap().len();
    assert!(n <= MAX_SESSIONS, "{n} sessions kept");
}

#[test]
fn password_hash() {
    let h = auth::hash_password("correct horse battery");
    assert!(
        h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "hash: {h}"
    );
    assert!(
        auth::check_password(&h, "correct horse battery")
            && !auth::check_password(&h, "correct horse batterz")
            && !auth::check_password(&h, "")
    );
    let h2 = auth::hash_password("correct horse battery");
    assert_ne!(h, h2, "no salt");
    let bads = [
        String::new(),
        "plain".to_string(),
        h.replacen("argon2id", "argon2i", 1),
        h.replacen("m=19456", "m=99999999", 1),
        h.replacen("t=2", "t=0", 1),
        h[..h.len() - 10].to_string(),
    ];
    for bad in bads {
        assert!(
            !auth::check_password(&bad, "correct horse battery"),
            "accepted {bad:?}"
        );
    }
}

#[tokio::test]
async fn status_api() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    for _ in 0..15 {
        hz.add(SAMPLE_EVERY);
        hz.s.sample();
    }
    let res = hz.get("/api/status", &tok).await;
    let v: StatusView = serde_json::from_slice(&res.body).unwrap();
    assert!(
        v.up && v.servers == "5"
            && v.servers_max == "32"
            && v.circuits == "7"
            && v.now.ends_with("Mbit/s")
            && !v.spark.is_empty()
            && v.registered.len() == 5
            && v.refused.len() == 4
            && v.limits_hit == "20"
            && v.per_minute != "0",
        "status: {v:?}"
    );
    assert_eq!(res.header("content-type"), "application/json");
}

#[tokio::test]
async fn status_shows_health_connections_and_network_limits() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    let res = hz.get("/api/status", &tok).await;
    let v: StatusView = serde_json::from_slice(&res.body).unwrap();
    assert!(
        v.health == "OK"
            && v.health_state == "ok"
            && v.health_load == "40%"
            && v.conns == "13"
            && v.conns_max == "352"
            && v.conns_detail.contains("13 in")
            && v.memory == "9.4 MiB of 192 MiB"
            && v.limits.len() == 4,
        "status: {v:?}"
    );
    let l = &v.limits[0];
    assert!(
        l.allowed == "4" && l.busiest == "2" && l.at_limit == "0 of 4 networks with servers",
        "servers per network: {l:?}"
    );
    let l = &v.limits[1];
    assert!(
        l.allowed == "36" && l.busiest == "5" && l.at_limit == "0 of 9 addresses connected",
        "connections per address: {l:?}"
    );
    let l = &v.limits[2];
    assert!(
        l.allowed == "10" && l.at_limit == "4 refused since start",
        "registrations a minute: {l:?}"
    );
    let page = hz.get("/status", &tok).await.text_body();
    for want in [
        "Health servers see",
        "data-health=\"ok\"",
        "All connections",
        "Limits per network",
        "36 at once, then 2 a second",
    ] {
        assert!(page.contains(want), "the status page lacks {want:?}");
    }
    let page = hz.get("/health", &tok).await.text_body();
    assert!(
        page.contains("Servers are told: OK"),
        "the health page doesn't say what servers are told"
    );
}

#[test]
fn formatting() {
    for (i, want) in [
        (0.0, "0 Mbit/s"),
        (850e3, "850 kbit/s"),
        (12.4e6, "12.4 Mbit/s"),
        (30e6, "30 Mbit/s"),
        (1.25e9, "1.25 Gbit/s"),
    ] {
        assert_eq!(fmt_bits(i), want, "fmt_bits({i})");
    }
    for (i, want) in [
        (0, "0"),
        (999, "999"),
        (1000, "1,000"),
        (1234567, "1,234,567"),
        (-1234, "-1,234"),
    ] {
        assert_eq!(num(i), want, "num({i})");
    }
    for (d, want) in [
        (30, "30 s"),
        (300, "5 min"),
        (3 * 3600 + 240, "3 h 4 min"),
        (76 * 3600, "3 days 4 h"),
    ] {
        assert_eq!(fmt_dur(Duration::from_secs(d)), want, "fmt_dur({d})");
    }
}

#[tokio::test]
async fn the_health_page_says_what_the_relay_checks() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    let port = Config::default().port;
    let page = hz.get("/health", &tok).await.text_body();
    for want in [
        "Checks",
        "Listening",
        &format!("On port {port}, UDP (QUIC) and TCP."),
        "Servers are told: OK",
        "Load 40%.",
        "Access keys required",
        "1 access key set. Only servers given one can register.",
        "Settings can be saved",
        "No warnings in the last hour",
        "Public addresses",
        "relay.example.com",
        "12D3KooWRe1ayFakeDataForScreenshotsOnly7rX2mQ9vB4nT8kLp",
        "Ports",
        &format!("{port}/UDP"),
        &format!("{port}/TCP"),
    ] {
        assert!(page.contains(want), "the health page lacks {want:?}");
    }
    // A warning in the last hour is counted and listed, and one older than that is not.
    hz.log
        .warn("a peer misbehaved", &[("reason", "too many streams")]);
    let page = hz.get("/health", &tok).await.text_body();
    assert!(
        page.contains("1 warning or error in the last hour"),
        "{page}"
    );
    assert!(page.contains("a peer misbehaved"));
    hz.add(Duration::from_secs(2 * 3600));
    let res = hz.login(PASSWORD).await;
    let (tok, _) = hz.session(&res);
    let page = hz.get("/health", &tok).await.text_body();
    assert!(
        page.contains("No warnings in the last hour"),
        "an old warning is not this hour's"
    );
    // Nothing secret is on it.
    assert!(!page.contains(SECRET_KEY) && !page.contains(SECRET_METRICS));
}

#[tokio::test]
async fn the_connect_page_walks_through_pointing_a_server_at_the_relay() {
    let hz = Harness::new();
    let (tok, _) = hz.setup().await;
    let page = hz.get("/connect", &tok).await.text_body();
    let port = Config::default().port;
    for want in [
        "Connect a server",
        "Open the relay's port",
        &format!("{port}/UDP"),
        &format!("{port}/TCP"),
        "Give the server owner an access key",
        "WITTYRELAY_KEYS",
        "Add the relay on the server",
        "Paste one of these addresses and the access key",
        "relay.example.com",
        "Check it worked",
        "every five minutes",
        "docker-compose.yml",
    ] {
        assert!(page.contains(want), "the connect page lacks {want:?}");
    }
    // The ports kept to this machine are said not to be opened, and are not in the list to open.
    assert!(page.contains("stay closed to the internet"));
    // Keys are never shown, not even the one that is set.
    assert!(!page.contains(SECRET_KEY) && !page.contains(SECRET_METRICS));
    // Just after the password is set, the page welcomes the person.
    let page = hz.get("/connect?welcome=1", &tok).await.text_body();
    assert!(page.contains("The password is set and you're signed in."));
}

/// A relay that counts how often its numbers are read.
struct Counting(Fake, std::sync::atomic::AtomicUsize);

impl Source for Counting {
    fn snapshot(&self) -> crate::snapshot::Snapshot {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.snapshot()
    }
}

#[tokio::test(start_paused = true)]
async fn the_sample_job_reads_the_counters_every_five_seconds_until_told_to_stop() {
    use std::sync::atomic::Ordering::SeqCst;
    let cfg = Config::default();
    let clock = Arc::new(Mutex::new(start()));
    let c2 = clock.clone();
    let now: Clock = Arc::new(move || *c2.lock().unwrap());
    let src = Arc::new(Counting(
        Fake::with_clock(&cfg, now.clone()),
        Default::default(),
    ));
    let dir = tempfile::tempdir().unwrap();
    let o = Options {
        config: cfg.clone(),
        config_path: dir.path().join("wittyrelay.json"),
        env: Arc::new(|_| None),
        data_dir: dir.path().display().to_string(),
        log: Logger::discard(Arc::new(LogRing::new(10))),
        now,
        load: Arc::new(|| Ok(Config::default())),
        setup_token: SETUP_TOKEN.into(),
    };
    let s = Server::new(src.clone(), o).unwrap();
    assert_eq!(SAMPLE_EVERY, Duration::from_secs(5));
    assert_eq!(src.1.load(SeqCst), 1, "one reading as it starts");
    let stop = Arc::new(Notify::new());
    let job = tokio::spawn(s.clone().run(stop.clone()));
    // The tokio clock is stopped and moves only as this test moves it.
    let pass = |secs: u64| async move {
        tokio::time::advance(Duration::from_secs(secs)).await;
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
    };
    pass(0).await;
    assert_eq!(src.1.load(SeqCst), 1, "the first tick is not a reading");
    pass(4).await;
    assert_eq!(src.1.load(SeqCst), 1, "four seconds in: not yet");
    pass(1).await;
    assert_eq!(src.1.load(SeqCst), 2, "five seconds in");
    pass(5).await;
    assert_eq!(src.1.load(SeqCst), 3, "ten");
    pass(4).await;
    assert_eq!(src.1.load(SeqCst), 3);
    // A long stall is one reading, not a burst to catch up.
    pass(60).await;
    assert_eq!(src.1.load(SeqCst), 4, "a missed tick is not made up");
    stop.notify_one();
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(job.is_finished(), "told to stop, it ends");
    pass(30).await;
    assert_eq!(src.1.load(SeqCst), 4, "and reads nothing more");
}

/// A relay whose circuits come and go as a test says, and that says so.
struct Switch {
    inner: Fake,
    busy: std::sync::atomic::AtomicBool,
    reads: std::sync::atomic::AtomicUsize,
    tx: tokio::sync::watch::Sender<u64>,
}

impl Switch {
    fn new(cfg: &Config, now: Clock) -> Arc<Switch> {
        Arc::new(Switch {
            inner: Fake::with_clock(cfg, now),
            busy: false.into(),
            reads: 0.into(),
            tx: tokio::sync::watch::channel(0).0,
        })
    }
    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn open_circuit(&self, open: bool) {
        self.busy.store(open, std::sync::atomic::Ordering::SeqCst);
        if open {
            self.tx.send_modify(|n| *n += 1);
        }
    }
}

impl Source for Switch {
    fn snapshot(&self) -> crate::snapshot::Snapshot {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut s = self.inner.snapshot();
        s.circuits = if self.busy.load(std::sync::atomic::Ordering::SeqCst) {
            3
        } else {
            0
        };
        s
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

fn bare_server(src: Arc<dyn Source>) -> (Arc<Server>, Arc<Mutex<SystemTime>>, tempfile::TempDir) {
    let cfg = Config::default();
    let clock = Arc::new(Mutex::new(start()));
    let c2 = clock.clone();
    let now: Clock = Arc::new(move || *c2.lock().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let o = Options {
        config: cfg,
        config_path: dir.path().join("wittyrelay.json"),
        env: Arc::new(|_| None),
        data_dir: dir.path().display().to_string(),
        log: Logger::discard(Arc::new(LogRing::new(10))),
        now,
        load: Arc::new(|| Ok(Config::default())),
        setup_token: SETUP_TOKEN.into(),
    };
    (Server::new(src, o).unwrap(), clock, dir)
}

async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

/// With no circuit open the sampler has no timer: an hour passes with no reading.
/// A circuit opening starts it; the last one closing stops it again.
#[tokio::test(start_paused = true)]
async fn the_sampler_sleeps_with_nothing_open() {
    let cfg = Config::default();
    let clock0: Clock = Arc::new(start);
    let src = Switch::new(&cfg, clock0);
    let (s, _clock, _dir) = bare_server(src.clone());
    assert_eq!(src.reads(), 1, "one reading as it starts");
    let stop = Arc::new(Notify::new());
    let job = tokio::spawn(s.clone().run(stop.clone()));
    let pass = |secs: u64| async move {
        tokio::time::advance(Duration::from_secs(secs)).await;
        settle().await;
    };
    for _ in 0..6 {
        pass(600).await;
    }
    assert_eq!(src.reads(), 1, "an hour with nothing open took a reading");

    src.open_circuit(true);
    settle().await;
    assert_eq!(src.reads(), 2, "a circuit opening takes a reading at once");
    pass(4).await;
    assert_eq!(src.reads(), 2);
    pass(1).await;
    assert_eq!(src.reads(), 3, "and then one every five seconds");
    pass(5).await;
    assert_eq!(src.reads(), 4);

    src.open_circuit(false);
    pass(5).await;
    assert_eq!(
        src.reads(),
        5,
        "the reading that sees none open is the last"
    );
    for _ in 0..6 {
        pass(600).await;
    }
    assert_eq!(src.reads(), 5, "an hour more with nothing open took none");
    stop.notify_one();
    settle().await;
    assert!(job.is_finished());
}

/// A page about to show rates takes a reading if the last is old, so a relay
/// that has been idle shows right numbers without a timer.
#[tokio::test]
async fn a_page_takes_a_reading_when_the_last_is_old() {
    let cfg = Config::default();
    let src = Switch::new(&cfg, Arc::new(start));
    let (s, clock, _dir) = bare_server(src.clone());
    assert_eq!(src.reads(), 1);
    s.sample_if_stale();
    assert_eq!(src.reads(), 1, "the reading from a moment ago is fresh");
    *clock.lock().unwrap() += Duration::from_secs(3600);
    s.sample_if_stale();
    assert_eq!(src.reads(), 2, "an hour old is stale");
    s.sample_if_stale();
    assert_eq!(src.reads(), 2, "and fresh again after it");
}

#[tokio::test]
async fn a_server_is_stopped_and_served_again_from_the_page() {
    let hz = Harness::new();
    let (tok, csrf) = hz.setup().await;
    let post = |path: &str, id: &str| {
        R::post(path)
            .cookie(COOKIE_SESSION, &tok)
            .form(&[("csrf", &csrf), ("id", id)])
    };
    let page = hz.get("/status", &tok).await.text_body();
    assert!(
        page.contains("srv-1c9e4a")
            && page.contains("Stop serving")
            && page.contains("Circuits now"),
        "the table of servers shows use and a button"
    );
    let res = hz.do_(post("/servers/block", "srv-1c9e4a")).await;
    assert!(
        res.status == 303 && res.header("location") == "/status?server=stopped-srv-1c9e4a",
        "{} {}",
        res.status,
        res.text_body()
    );
    let v: StatusView = serde_json::from_slice(&hz.get("/api/status", &tok).await.body).unwrap();
    assert!(
        v.registered.len() == 4
            && v.blocked.len() == 1
            && v.blocked[0].id == "srv-1c9e4a"
            && v.registered.iter().all(|r| r.id != "srv-1c9e4a"),
        "{v:?}"
    );
    let page = hz
        .get("/status?server=stopped-srv-1c9e4a", &tok)
        .await
        .text_body();
    assert!(page.contains("Stopped serving srv-1c9e4a") && page.contains("Serve again"));
    let res = hz.do_(post("/servers/unblock", "srv-1c9e4a")).await;
    assert_eq!(res.status, 303, "{}", res.text_body());
    let v: StatusView = serde_json::from_slice(&hz.get("/api/status", &tok).await.body).unwrap();
    assert!(v.registered.len() == 5 && v.blocked.is_empty(), "{v:?}");
    // An unknown server is refused, and a form without the session's token.
    let res = hz.do_(post("/servers/unblock", "srv-000000")).await;
    assert_eq!(res.status, 422);
    let res = hz
        .do_(
            R::post("/servers/block")
                .cookie(COOKIE_SESSION, &tok)
                .form(&[("csrf", "wrong"), ("id", "srv-1c9e4a")]),
        )
        .await;
    assert_eq!(res.status, 403);
    // Not for anyone who isn't signed in, and only by POST.
    let res = hz
        .do_(R::post("/servers/block").form(&[("id", "srv-1c9e4a")]))
        .await;
    assert_eq!(res.status, 401);
    assert_eq!(hz.get("/servers/block", &tok).await.status, 405);
}

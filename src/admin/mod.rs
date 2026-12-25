// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyRelay's admin page: the relay's status and health, its settings, and
//! how to connect a server, for whoever runs it.
//!
//! It is off unless a listen address is set, and meant for localhost (in
//! Docker: published to 127.0.0.1 on the host). Every page but sign-in needs
//! the admin password, kept as an argon2id hash. Pages are rendered here with
//! minijinja; the stylesheet, one small script and the icon are embedded in the
//! binary, and the Content-Security-Policy allows nothing else.
//!
//! It never shows what the relay carries, access keys, the metrics token, or
//! who uses the relay: counts, and short IDs that mean nothing outside this
//! run. docs/ADMIN.md lists every endpoint.

pub mod auth;
pub mod fake;
pub mod history;
mod pages;
mod public;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::config::{Config, split_host_port};
use crate::httpd::{Handler, Req, Resp, parse_form};
use crate::logring::Logger;
use crate::snapshot::Snapshot;
use crate::util::{Clock, random_token, system_clock};

use auth::{Limiter, Session, Sessions, digest};
use history::{History, SAMPLE_EVERY};

pub const COOKIE_SESSION: &str = "__Host-wittyrelay";
/// The sign-in form's CSRF token, before there is a session.
pub const COOKIE_PRE: &str = "__Host-wittyrelay-pre";
pub const MAX_FORM: usize = 16 << 10;

const CSS: &str = include_str!("static/app.css");
const JS: &str = include_str!("static/app.js");
const ICON: &str = include_str!("static/icon.svg");

/// The relay as the page sees it.
pub trait Source: Send + Sync {
    fn snapshot(&self) -> Snapshot;

    /// Changes whenever something the sampler's timer depends on happens (a
    /// circuit opens). A source that never says so is sampled only when asked.
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        tokio::sync::watch::channel(0).1
    }

    /// Runs with the limits, keys, name and note of `cfg` from now on; returns
    /// what it runs with.
    fn apply(&self, cfg: &Config) -> Result<Config, String> {
        Ok(cfg.clone())
    }

    /// Stops serving the server shown as `id`, or serves it again.
    fn block(&self, _id: &str, _block: bool) -> Result<(), String> {
        Err("this relay can't stop serving a server".into())
    }

    /// How a relay for everybody stands. None where there can't be one.
    fn public(&self) -> Option<crate::public::Now> {
        None
    }

    /// Takes what its owner decided, and returns what the relay runs with then.
    fn set_public(&self, _set: crate::public::Public) -> Result<Config, String> {
        Err("This relay can't be opened to everybody.".into())
    }

    /// Blocks a key or an address, or lets it in again. `net`: with a key, the address it comes from as well.
    fn block_named(&self, _who: &str, _block: bool, _net: bool) -> Result<(), String> {
        Err("This relay can't block anybody.".into())
    }

    /// The codes given out.
    fn codes(&self) -> Vec<crate::codes::Listed> {
        Vec::new()
    }

    /// The text of the code with this ID.
    fn code(&self, _id: &str) -> Result<String, String> {
        Err("There is no such code.".into())
    }

    /// Makes a code and returns its ID.
    fn make_code(&self, _name: &str, _servers: u32) -> Result<String, String> {
        Err("This relay can't make codes.".into())
    }

    /// Takes a code back: the servers that came in with it are cut off.
    fn take_back(&self, _id: &str) -> Result<(), String> {
        Err("There is no such code.".into())
    }
}

impl Source for crate::service::Relay {
    fn snapshot(&self) -> Snapshot {
        crate::service::Relay::snapshot(self)
    }

    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.core.m.subscribe()
    }

    fn apply(&self, cfg: &Config) -> Result<Config, String> {
        self.core.apply(cfg).map(|c| (*c).clone())
    }

    fn block(&self, id: &str, block: bool) -> Result<(), String> {
        self.core.block(id, block)
    }

    fn public(&self) -> Option<crate::public::Now> {
        Some(self.core.public_now())
    }

    fn set_public(&self, set: crate::public::Public) -> Result<Config, String> {
        self.core.set_public(set)?;
        Ok((*self.core.cfg()).clone())
    }

    fn block_named(&self, who: &str, block: bool, net: bool) -> Result<(), String> {
        if !block {
            return self.core.unblock_named(who);
        }
        if net && let Some(ip) = self.core.address_of(who) {
            self.core.block_named(&ip.to_string())?;
        }
        self.core.block_named(who)
    }

    fn codes(&self) -> Vec<crate::codes::Listed> {
        self.core.registry.codes.list()
    }

    fn code(&self, id: &str) -> Result<String, String> {
        self.core.code(Some(id)).map(|(_, code)| code)
    }

    fn make_code(&self, name: &str, servers: u32) -> Result<String, String> {
        self.core
            .registry
            .codes
            .make(name, servers)
            .map(|(id, _)| id)
    }

    fn take_back(&self, id: &str) -> Result<(), String> {
        match self.core.registry.take_back(id)? {
            true => Ok(()),
            false => Err("There is no such code.".into()),
        }
    }
}

/// What the page is given besides the relay.
pub struct Options {
    /// What the relay runs with.
    pub config: Config,
    /// Where settings are saved.
    pub config_path: PathBuf,
    /// The environment.
    pub env: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    /// Where admin.json is kept.
    pub data_dir: String,
    /// The log; its ring holds recent warnings and errors, its level is changed live.
    pub log: Logger,
    pub now: Clock,
    /// Reads the configuration as the relay would at its next start, to tell
    /// whether a restart is waiting.
    pub load: Arc<dyn Fn() -> Result<Config, String> + Send + Sync>,
    /// The one-time token that sets the first password. Made here when empty.
    pub setup_token: String,
}

impl Options {
    pub fn new(config: Config, config_path: PathBuf, data_dir: String, log: Logger) -> Options {
        Options {
            config,
            config_path,
            env: Arc::new(|k| std::env::var(k).ok()),
            data_dir,
            log,
            now: system_clock(),
            load: Arc::new(|| crate::config::load().map_err(|(_, e)| e)),
            setup_token: String::new(),
        }
    }
}

/// The admin page.
pub struct Server {
    pub(crate) src: Arc<dyn Source>,
    pub(crate) o: Mutex<Options>,
    pub(crate) env: minijinja::Environment<'static>,
    pub(crate) sess: Sessions,
    pub(crate) lim: Limiter,
    pub(crate) hist: History,
    /// Circuits open at the last reading.
    open: std::sync::atomic::AtomicI64,
    /// The setup token while there is no password; "" after.
    setup: Mutex<String>,
}

impl Server {
    pub fn new(src: Arc<dyn Source>, mut o: Options) -> Result<Arc<Server>, String> {
        let mut env = minijinja::Environment::new();
        for (name, text) in [
            ("layout.html", include_str!("templates/layout.html")),
            ("lockup.html", include_str!("templates/lockup.html")),
            ("messages.html", include_str!("templates/messages.html")),
            ("cardfoot.html", include_str!("templates/cardfoot.html")),
            ("setup.html", include_str!("templates/setup.html")),
            ("login.html", include_str!("templates/login.html")),
            ("status.html", include_str!("templates/status.html")),
            ("health.html", include_str!("templates/health.html")),
            ("connect.html", include_str!("templates/connect.html")),
            ("public.html", include_str!("templates/public.html")),
            ("settings.html", include_str!("templates/settings.html")),
        ] {
            env.add_template(name, text).map_err(|e| e.to_string())?;
        }
        let setup = if auth::read_hash(&o.data_dir).is_err() {
            if o.setup_token.is_empty() {
                random_token(18)
            } else {
                o.setup_token.clone()
            }
        } else {
            String::new()
        };
        o.setup_token = String::new();
        let now = o.now.clone();
        let s = Arc::new(Server {
            src,
            sess: Sessions::new(now.clone()),
            lim: Limiter::new(5, 30, Duration::from_secs(15 * 60), now),
            hist: History::new(120),
            open: 0.into(),
            env,
            o: Mutex::new(o),
            setup: Mutex::new(setup),
        });
        s.sample();
        Ok(s)
    }

    pub(crate) fn data_dir(&self) -> String {
        self.o.lock().unwrap().data_dir.clone()
    }
    pub(crate) fn log(&self) -> Logger {
        self.o.lock().unwrap().log.clone()
    }
    pub(crate) fn now(&self) -> std::time::SystemTime {
        (self.o.lock().unwrap().now)()
    }

    /// What the relay runs with now, after a reload from outside this page.
    pub fn set_running(&self, cfg: Config) {
        self.o.lock().unwrap().config = cfg;
    }

    pub(crate) fn setup_lock(&self) -> std::sync::MutexGuard<'_, String> {
        self.setup.lock().unwrap()
    }

    fn has_password(&self) -> bool {
        auth::read_hash(&self.data_dir()).is_ok()
    }

    /// The token that sets the first password, or "" once one is set.
    pub fn setup_token(&self) -> String {
        let has = self.has_password();
        let mut g = self.setup.lock().unwrap();
        if !g.is_empty() && has {
            g.clear(); // set from the command line meanwhile
        }
        g.clone()
    }

    /// Reads the counters once, and says how many circuits were open.
    pub fn sample(&self) -> i64 {
        let snap = self.src.snapshot();
        self.hist
            .add(self.now(), snap.bytes_total, snap.circuits_total);
        self.open
            .store(snap.circuits, std::sync::atomic::Ordering::Relaxed);
        snap.circuits
    }

    /// A reading for a page that is about to show rates, unless one is fresh:
    /// with nothing open nothing else takes them.
    pub(crate) fn sample_if_stale(&self) {
        let fresh = self
            .hist
            .last_at()
            .is_some_and(|t| crate::util::since(self.now(), t) < SAMPLE_EVERY.as_secs_f64());
        if !fresh {
            self.sample();
        }
    }

    /// Samples the relay's counters every few seconds while circuits are open,
    /// until `stop`, for rates, peaks and the bandwidth graph. With none open
    /// it sleeps with no timer until the relay says one opened (and a page asks
    /// for fresh numbers by itself).
    pub async fn run(self: Arc<Self>, stop: Arc<Notify>) {
        use tokio::time::{Instant, sleep_until};
        let mut wake = self.src.subscribe();
        let mut next: Option<Instant> = None;
        let mut closed = false;
        let mut busy = self.open.load(std::sync::atomic::Ordering::Relaxed) > 0;
        loop {
            if busy && next.is_none() {
                next = Some(Instant::now() + SAMPLE_EVERY);
            }
            tokio::select! {
                _ = stop.notified() => return,
                r = wake.changed(), if !closed => {
                    if r.is_err() {
                        // A source that never says: only the timer and the pages sample.
                        closed = true;
                    } else if !busy {
                        busy = self.sample() > 0;
                    }
                }
                _ = async {
                    match next {
                        Some(t) => sleep_until(t).await,
                        None => std::future::pending().await,
                    }
                } => {
                    busy = self.sample() > 0;
                    next = busy.then(|| Instant::now() + SAMPLE_EVERY);
                }
            }
        }
    }

    pub fn http_handler(self: &Arc<Self>) -> Handler {
        let s = self.clone();
        Arc::new(move |req| {
            let s = s.clone();
            Box::pin(async move { s.handle(req).await })
        })
    }

    /// Serves one request: security headers, the Host check, a cross-site
    /// check and size limit on every POST, then the routes.
    pub async fn handle(&self, req: Req) -> Resp {
        let mut r = if !self.host_allowed(&req.host) {
            Resp::error(
                421,
                "This page isn't served by that name. Add it to WITTYRELAY_ADMIN_HOSTS.",
            )
        } else if req.method != "GET" && req.method != "HEAD" && !same_origin(&req) {
            Resp::error(403, "Refused: this came from another site.")
        } else {
            self.route(&req).await
        };
        let h = |r: &mut Resp, k: &str, v: &str| r.set(k, v);
        h(
            &mut r,
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        );
        h(&mut r, "x-content-type-options", "nosniff");
        h(&mut r, "x-frame-options", "DENY");
        // Not no-referrer: with it, browsers send "Origin: null" on a form post.
        h(&mut r, "referrer-policy", "same-origin");
        h(&mut r, "cross-origin-opener-policy", "same-origin");
        h(&mut r, "cross-origin-resource-policy", "same-origin");
        h(
            &mut r,
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), interest-cohort=()",
        );
        h(
            &mut r,
            "cache-control",
            if req.path.starts_with("/assets/") {
                "no-cache"
            } else {
                "no-store"
            },
        );
        r
    }

    async fn route(&self, req: &Req) -> Resp {
        let get = req.method == "GET" || req.method == "HEAD";
        let post = req.method == "POST";
        let path = req.path.as_str();
        let methods: &[&str] = match path {
            "/" | "/status" | "/health" | "/connect" | "/api/status" | "/favicon.ico" => &["GET"],
            "/setup" | "/login" | "/settings" | "/public" => &["GET", "POST"],
            "/logout" | "/password" | "/codes/new" | "/codes/take-back" | "/servers/block"
            | "/servers/unblock" | "/public/switch" | "/public/block" | "/public/unblock" => {
                &["POST"]
            }
            p if p.starts_with("/assets/") => &["GET"],
            _ => return Resp::error(404, "404 page not found"),
        };
        let allowed = (get && methods.contains(&"GET")) || (post && methods.contains(&"POST"));
        if !allowed {
            let mut r = Resp::error(405, "Method Not Allowed");
            r.set("allow", &methods.join(", "));
            return r;
        }
        match (path, post) {
            ("/", _) => self.root(req),
            ("/setup", false) => self.setup_page(req),
            ("/setup", true) => self.setup_post(req).await,
            ("/login", false) => self.login_page(req),
            ("/login", true) => self.login_post(req).await,
            ("/favicon.ico", _) => Resp::redirect(301, "/assets/icon.svg"),
            (p, _) if p.starts_with("/assets/") => asset(&p["/assets/".len()..]),
            _ => {
                // Everything else needs a live session, and a POST its CSRF token.
                let (token, sess, form) = match self.signed_in(req) {
                    Ok(x) => x,
                    Err(r) => return r,
                };
                let c = Signed { token, sess, form };
                match path {
                    "/logout" => self.logout(req, &c),
                    "/status" => self.status_page(req, &c),
                    "/health" => self.health_page(req, &c),
                    "/connect" => self.connect_page(req, &c),
                    "/public" if post => self.public_post(req, &c),
                    "/public" => self.public_page(req, &c),
                    "/public/switch" => self.public_switch(req, &c),
                    "/public/block" => self.public_block(req, &c, true),
                    "/public/unblock" => self.public_block(req, &c, false),
                    "/settings" if post => self.settings_post(req, &c),
                    "/settings" => self.settings_page(req, &c),
                    "/password" => self.password_post(req, &c).await,
                    "/codes/new" => self.code_new(req, &c),
                    "/codes/take-back" => self.code_take_back(req, &c),
                    "/servers/block" => self.server_post(req, &c, true),
                    "/servers/unblock" => self.server_post(req, &c, false),
                    "/api/status" => self.api_status(),
                    _ => Resp::error(404, "404 page not found"),
                }
            }
        }
    }

    /// Lets a request through only with a live session, and a POST only with
    /// that session's CSRF token as well.
    fn signed_in(&self, req: &Req) -> Result<(String, Session, Vec<(String, String)>), Resp> {
        let token = req.cookie(COOKIE_SESSION).unwrap_or_default();
        let Some(sess) = self.sess.get(&token) else {
            if req.path.starts_with("/api/") || req.method != "GET" {
                return Err(Resp::error(401, "Sign in first."));
            }
            let to = if self.setup_token().is_empty() {
                "/login"
            } else {
                "/setup"
            };
            return Err(Resp::redirect(303, to));
        };
        let mut form = vec![];
        if req.method == "POST" {
            form = parse_post(req)?;
            let got = form_get(&form, "csrf");
            if !token_equal(got, &sess.csrf) {
                return Err(Resp::error(
                    403,
                    "This form has expired. Go back, reload the page and try again.",
                ));
            }
        }
        Ok((token, sess, form))
    }

    /// Refuses names that aren't this machine's, an address, or one set in
    /// Admin.Hosts, so a site that points its own name at 127.0.0.1 (DNS
    /// rebinding) is refused.
    fn host_allowed(&self, hostport: &str) -> bool {
        let host = host_of(hostport);
        if host == "localhost" || host.ends_with(".localhost") {
            return true;
        }
        if host.parse::<std::net::IpAddr>().is_ok() {
            return true;
        }
        let o = self.o.lock().unwrap();
        o.config
            .admin
            .hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&host))
    }

    pub(crate) fn start_session(&self, r: &mut Resp) {
        let (token, _) = self.sess.start();
        set_cookie(
            r,
            COOKIE_SESSION,
            &token,
            auth::SESSION_MAX.as_secs() as i64,
        );
        set_cookie(r, COOKIE_PRE, "", -1);
    }
}

pub(crate) struct Signed {
    pub token: String,
    pub sess: Session,
    pub form: Vec<(String, String)>,
}

fn host_of(hostport: &str) -> String {
    let h = match split_host_port(hostport) {
        Some((h, _)) => h,
        None => hostport.to_string(),
    };
    h.trim_matches(|c| c == '[' || c == ']').to_lowercase()
}

/// A form posted from another site is refused, by the browser's own word
/// (Sec-Fetch-Site) and by Origin, before the CSRF token is looked at.
fn same_origin(r: &Req) -> bool {
    let site = r.header("sec-fetch-site");
    if !site.is_empty() && site != "same-origin" && site != "none" {
        return false;
    }
    let o = r.header("origin");
    if !o.is_empty() {
        let host = match o.split_once("://") {
            Some((_, rest)) => rest.split(['/', '?', '#']).next().unwrap_or(""),
            None => "",
        };
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        if !host.eq_ignore_ascii_case(&r.host) {
            return false;
        }
    }
    true
}

/// Whether the browser will keep a Secure cookie: over HTTPS (at a proxy in
/// front), or from this machine.
pub(crate) fn secure_context(r: &Req) -> bool {
    if r.header("x-forwarded-proto").eq_ignore_ascii_case("https") {
        return true;
    }
    let host = host_of(&r.host);
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn token_equal(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    use subtle::ConstantTimeEq;
    digest(a).ct_eq(&digest(b)).unwrap_u8() == 1
}

pub(crate) fn set_cookie(r: &mut Resp, name: &str, value: &str, max_age: i64) {
    let age = if max_age < 0 {
        "Max-Age=0".to_string()
    } else {
        format!("Max-Age={max_age}")
    };
    r.add(
        "set-cookie",
        &format!("{name}={value}; Path=/; {age}; HttpOnly; Secure; SameSite=Strict"),
    );
}

pub(crate) fn client_key(r: &Req) -> String {
    match split_host_port(&r.remote) {
        Some((h, _)) => h,
        None => r.remote.clone(),
    }
}

/// The CSRF token of the sign-in and setup forms: a cookie and the same value
/// in the form (double submit), since there is no session yet. The second value
/// is a cookie to set, when a new token was made.
pub(crate) fn pre_token(r: &Req) -> (String, Option<String>) {
    if let Some(c) = r.cookie(COOKIE_PRE)
        && (32..=64).contains(&c.len())
    {
        return (c, None);
    }
    let t = random_token(32);
    (t.clone(), Some(t))
}

pub(crate) fn with_pre(mut r: Resp, new: Option<String>) -> Resp {
    if let Some(t) = new {
        set_cookie(&mut r, COOKIE_PRE, &t, 3600);
    }
    r
}

pub(crate) fn pre_token_ok(r: &Req, form: &[(String, String)]) -> bool {
    r.cookie(COOKIE_PRE)
        .is_some_and(|c| token_equal(&c, form_get(form, "csrf")))
}

/// The form of a POST, or the answer to refuse it with.
pub(crate) fn parse_post(req: &Req) -> Result<Vec<(String, String)>, Resp> {
    if req.body.len() > MAX_FORM {
        return Err(Resp::error(413, "That form is too big."));
    }
    Ok(parse_form(&req.body))
}

pub(crate) fn form_get<'a>(f: &'a [(String, String)], k: &str) -> &'a str {
    f.iter()
        .find(|(n, _)| n == k)
        .map_or("", |(_, v)| v.as_str())
}

pub(crate) fn form_has(f: &[(String, String)], k: &str) -> bool {
    f.iter().any(|(n, _)| n == k)
}

fn asset(name: &str) -> Resp {
    let (body, ctype): (&str, &str) = match name {
        "app.css" => (CSS, "text/css; charset=utf-8"),
        "app.js" => (JS, "text/javascript; charset=utf-8"),
        "icon.svg" => (ICON, "image/svg+xml"),
        _ => return Resp::error(404, "404 page not found"),
    };
    let mut r = Resp::new(200);
    r.set("content-type", ctype);
    r.body = body.as_bytes().to_vec();
    r
}

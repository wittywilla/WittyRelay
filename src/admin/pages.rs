// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The pages and what they are given.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{Config, split_host_port};
use crate::httpd::{Req, Resp, parse_form};
use crate::logring::Level;
use crate::settings::{SaveError, Settings, save_settings, settings_from_env};
use crate::util::{dur_between, fmt_clock, fmt_date_time, fmt_log_time, random_token};

use super::auth::{self, Session};
use super::history::sparkline;
use super::*;

/// What every template gets.
#[derive(Serialize)]
pub(super) struct Page {
    title: String,
    nav: String,
    csrf: String,
    signed: bool,
    name: String,
    up: bool,
    ver: String,
    flash: String,
    pub(super) error: String,
    secure: bool,
    pub(super) data: minijinja::Value,
}

impl Page {
    pub(super) fn new(title: &str, nav: &str) -> Page {
        Page {
            title: title.into(),
            nav: nav.into(),
            csrf: String::new(),
            signed: false,
            name: String::new(),
            up: false,
            ver: String::new(),
            flash: String::new(),
            error: String::new(),
            secure: false,
            data: minijinja::Value::UNDEFINED,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Refusal {
    pub label: String,
    pub count: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ServerRow {
    pub id: String,
    pub devices: String,
    pub circuits: String,
    pub carried: String,
    pub refusal: String,
    pub renews: String,
}

/// A server the operator stopped serving.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct BlockedRow {
    pub id: String,
}

/// One per-network limit: what it allows, the busiest network or address now,
/// and how many are at the limit. Numbers only.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct LimitRow {
    pub label: String,
    pub allowed: String,
    pub busiest: String,
    pub at_limit: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct StatusView {
    pub up: bool,
    /// What servers are told, in words.
    pub health: String,
    pub health_state: String,
    pub health_load: String,
    pub health_note: String,
    pub conns: String,
    pub conns_max: String,
    pub conns_detail: String,
    pub memory: String,
    pub limits: Vec<LimitRow>,
    pub state: String,
    pub version: String,
    pub uptime: String,
    pub started: String,
    pub servers: String,
    pub servers_max: String,
    pub places: String,
    pub circuits: String,
    pub circuits_max: String,
    pub opened: String,
    pub per_minute: String,
    pub now: String,
    pub peak: String,
    pub peak_at: String,
    pub cap: String,
    pub relayed: String,
    pub spark: String,
    pub spark_top: String,
    pub limits_hit: String,
    pub refused: Vec<Refusal>,
    pub registered: Vec<ServerRow>,
    pub blocked: Vec<BlockedRow>,
}

/// What each refusal reason means to whoever runs the relay.
fn refusal_label(k: &str) -> Option<&'static str> {
    Some(match k {
        "busy" => "Too many registrations from one address in a minute",
        "key" => "Server without a code of this relay",
        "full" => "Registration refused: relay full, or too many servers from one address",
        "bad" => "Registration the relay couldn't read",
        "reserve" => "Place asked for by a server that isn't registered",
        "connect" => "Device its server didn't list",
        "circuit-limit" => "Connection refused: a server's connection limit",
        "reservation-limit" => "Place refused: the relay's place limit",
        "circuit-refused" => "Connection refused",
        "reservation-refused" => "Place refused",
        "circuit-no-reservation" => "Connection to a server holding no place",
        "circuit-failed" => "Connection the server didn't answer",
        "circuit-malformed" => "Connection request the relay couldn't read",
        "reservation-malformed" => "Place request the relay couldn't read",
        _ => return None,
    })
}

#[derive(Serialize)]
struct Check {
    state: &'static str,
    title: String,
    detail: String,
}

#[derive(Serialize)]
struct PortRow {
    port: String,
    proto: &'static str,
    #[serde(rename = "what")]
    use_: &'static str,
    public: bool,
}

#[derive(Serialize)]
struct LogLine {
    time: String,
    level: String,
    message: String,
    detail: String,
}

#[derive(Serialize)]
struct HealthView {
    checks: Vec<Check>,
    id: String,
    addrs: Vec<String>,
    ports: Vec<PortRow>,
    errors: Vec<LogLine>,
}

#[derive(Serialize)]
struct ConnectView {
    welcome: bool,
    addrs: Vec<String>,
    open: bool,
    ports: Vec<PortRow>,
    codes: Vec<CodeRow>,
    /// The code being shown: its name, its text and its picture.
    shown: Option<ShownCode>,
    taken: bool,
}

#[derive(Serialize)]
struct CodeRow {
    id: String,
    name: String,
    servers: String,
}

#[derive(Serialize)]
struct ShownCode {
    name: String,
    text: String,
    qr: String,
}

#[derive(Serialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct Field {
    name: String,
    label: String,
    hint: String,
    unit: String,
    value: String,
    kind: &'static str,
    min: String,
    max: String,
    max_len: usize,
    options: Vec<&'static str>,
    env: String,
}

#[derive(Serialize)]
struct Group {
    title: &'static str,
    hint: &'static str,
    fields: Vec<Field>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct SettingsView {
    groups: Vec<Group>,
    config_path: String,
    pending: bool,
    load_err: String,
    saved: bool,
    applied: bool,
    pw_error: String,
    pw_changed: bool,
}

const INSECURE_MESSAGE: &str = "Signing in works only over HTTPS or from this machine (localhost). Open it through an SSH tunnel or a reverse proxy with HTTPS; README, \"Admin page\".";

fn too_many(wait: Duration) -> String {
    let m = (wait.as_secs() / 60) as i64 + 1;
    format!(
        "Too many wrong tries. Wait {m} minute{} and try again.",
        if m == 1 { "" } else { "s" }
    )
}

fn htmlr(code: u16, body: String) -> Resp {
    let mut r = Resp::new(code);
    r.set("content-type", "text/html; charset=utf-8");
    r.body = body.into_bytes();
    r
}

impl Server {
    pub(crate) fn cfg(&self) -> Config {
        self.o.lock().unwrap().config.clone()
    }
    fn config_path(&self) -> std::path::PathBuf {
        self.o.lock().unwrap().config_path.clone()
    }
    fn env_get(&self, k: &str) -> Option<String> {
        let f = self.o.lock().unwrap().env.clone();
        f(k)
    }
    fn load_cfg(&self) -> Result<Config, String> {
        let f = self.o.lock().unwrap().load.clone();
        f()
    }

    pub(super) fn render(
        &self,
        req: &Req,
        name: &str,
        code: u16,
        mut p: Page,
        signed: Option<&Session>,
    ) -> Resp {
        let snap = self.src.snapshot();
        p.name = self.cfg().name;
        p.up = snap.ready;
        p.ver = snap.version;
        p.secure = secure_context(req);
        if let Some(s) = signed {
            p.signed = true;
            p.csrf = s.csrf.clone();
        }
        let tpl = format!("{name}.html");
        let out = self
            .env
            .get_template(&tpl)
            .and_then(|t| t.render(minijinja::Value::from(minijinja::value::Serde(&p))));
        match out {
            Ok(b) => htmlr(code, b),
            Err(e) => {
                self.log().error(
                    "the admin page couldn't be drawn",
                    &[("page", name), ("err", &e.to_string())],
                );
                Resp::error(500, "This page couldn't be drawn.")
            }
        }
    }

    pub(super) fn root(&self, req: &Req) -> Resp {
        if req
            .cookie(COOKIE_SESSION)
            .is_some_and(|c| self.sess.get(&c).is_some())
        {
            return Resp::redirect(303, "/status");
        }
        if !self.setup_token().is_empty() {
            return Resp::redirect(303, "/setup");
        }
        Resp::redirect(303, "/login")
    }

    // ---- first password ----

    pub(super) fn setup_page(&self, req: &Req) -> Resp {
        if self.setup_token().is_empty() {
            return Resp::redirect(303, "/login");
        }
        let (csrf, new) = pre_token(req);
        let mut p = Page::new("Set the admin password", "");
        p.csrf = csrf;
        with_pre(self.render(req, "setup", 200, p, None), new)
    }

    fn pre_fail(&self, req: &Req, name: &str, title: &str, code: u16, msg: &str) -> Resp {
        let (csrf, new) = pre_token(req);
        let mut p = Page::new(title, "");
        p.csrf = csrf;
        p.error = msg.into();
        with_pre(self.render(req, name, code, p, None), new)
    }

    pub(super) async fn setup_post(&self, req: &Req) -> Resp {
        let want = self.setup_token();
        if want.is_empty() {
            return Resp::redirect(303, "/login");
        }
        let form = match parse_post(req) {
            Ok(f) => f,
            Err(r) => return r,
        };
        if !pre_token_ok(req, &form) {
            return Resp::error(
                403,
                "This form has expired. Go back, reload the page and try again.",
            );
        }
        let fail =
            |code: u16, msg: &str| self.pre_fail(req, "setup", "Set the admin password", code, msg);
        if !secure_context(req) {
            return fail(403, INSECURE_MESSAGE);
        }
        let who = client_key(req);
        if let Some(wait) = self.lim.blocked(&who) {
            return fail(429, &too_many(wait));
        }
        if !token_equal(form_get(&form, "token").trim(), &want) {
            self.lim.failed(&who);
            self.log().warn(
                "admin setup: wrong setup token",
                &[("reason", "setup-token")],
            );
            return fail(
                401,
                "That isn't the setup token. It's in the relay's log: docker compose logs wittyrelay | grep \"setup token\"",
            );
        }
        let pw = form_get(&form, "password").to_string();
        let msg = auth::check_new_password(&pw, form_get(&form, "again"));
        if !msg.is_empty() {
            return fail(422, &msg);
        }
        let hash = auth::hash_password_async(pw).await;
        let dir = self.data_dir();
        let res = {
            let mut g = self.setup_lock();
            if g.is_empty() {
                return Resp::redirect(303, "/login");
            }
            let r = auth::write_hash(&dir, &hash);
            if r.is_ok() {
                g.clear();
            }
            r
        };
        if let Err(e) = res {
            self.log()
                .error("the admin password couldn't be kept", &[("err", &e)]);
            return fail(
                500,
                "The password couldn't be saved in the data directory. Is /data writable?",
            );
        }
        self.lim.succeeded(&who);
        self.log().info("the admin password is set", &[]);
        let mut r = Resp::redirect(303, "/connect?welcome=1");
        self.start_session(&mut r);
        r
    }

    // ---- sign in and out ----

    pub(super) fn login_page(&self, req: &Req) -> Resp {
        if !self.setup_token().is_empty() {
            return Resp::redirect(303, "/setup");
        }
        if req
            .cookie(COOKIE_SESSION)
            .is_some_and(|c| self.sess.get(&c).is_some())
        {
            return Resp::redirect(303, "/status");
        }
        let (csrf, new) = pre_token(req);
        let mut p = Page::new("Sign in", "");
        p.csrf = csrf;
        if form_has(&parse_form(req.query.as_bytes()), "out") {
            p.flash = "You're signed out.".into();
        }
        with_pre(self.render(req, "login", 200, p, None), new)
    }

    pub(super) async fn login_post(&self, req: &Req) -> Resp {
        let form = match parse_post(req) {
            Ok(f) => f,
            Err(r) => return r,
        };
        if !pre_token_ok(req, &form) {
            return Resp::error(
                403,
                "This form has expired. Go back, reload the page and try again.",
            );
        }
        let fail = |code: u16, msg: &str| self.pre_fail(req, "login", "Sign in", code, msg);
        if !secure_context(req) {
            return fail(403, INSECURE_MESSAGE);
        }
        let who = client_key(req);
        if let Some(wait) = self.lim.blocked(&who) {
            return fail(429, &too_many(wait));
        }
        let Ok(hash) = auth::read_hash(&self.data_dir()) else {
            return Resp::redirect(303, "/setup");
        };
        if !auth::check_password_async(hash, form_get(&form, "password").to_string()).await {
            self.lim.failed(&who);
            self.log()
                .warn("admin sign-in: wrong password", &[("reason", "password")]);
            return fail(401, "That isn't the admin password.");
        }
        self.lim.succeeded(&who);
        let mut r = Resp::redirect(303, "/status");
        self.start_session(&mut r);
        r
    }

    pub(super) fn logout(&self, _req: &Req, c: &Signed) -> Resp {
        self.sess.end(&c.token);
        let mut r = Resp::redirect(303, "/login?out=1");
        set_cookie(&mut r, COOKIE_SESSION, "", -1);
        r
    }

    // ---- status ----

    pub(super) fn status_view(&self) -> StatusView {
        let snap = self.src.snapshot();
        self.sample_if_stale();
        let rt = self.hist.rates();
        let now = self.now();
        let o = &snap.offer;
        let mut v = StatusView {
            up: snap.ready,
            state: if snap.ready { "Up" } else { "Starting" }.into(),
            version: snap.version.clone(),
            uptime: fmt_dur(dur_between(now, snap.started)),
            started: fmt_date_time(snap.started),
            servers: num(snap.servers),
            servers_max: num(o.servers),
            places: num(snap.reservations),
            circuits: num(snap.circuits),
            circuits_max: num(o.servers * o.circuits),
            opened: num(snap.circuits_total),
            per_minute: num(rt.per_minute),
            now: fmt_bits(rt.now),
            peak: fmt_bits(rt.peak),
            relayed: fmt_bytes(snap.bytes_total),
            spark: sparkline(&rt.rates, 600.0, 120.0, 119),
            spark_top: fmt_bits(rt.rates.iter().cloned().fold(0.0, f64::max)),
            ..Default::default()
        };
        v.peak_at = match rt.peak_at {
            Some(at) => format!(
                "at {}, {} ago",
                fmt_clock(at),
                fmt_dur(dur_between(now, at))
            ),
            None => "nothing relayed yet".into(),
        };
        v.cap = if o.total_kbps > 0 {
            format!("Cap: {} each way", fmt_bits(o.total_kbps as f64 * 1000.0))
        } else {
            "No overall cap".into()
        };
        let mut hit = 0;
        // libp2p reports what the relay's own list refused ("connect", "reserve")
        // once more as "denied": count each refusal once.
        let mut reasons: Vec<&String> = snap
            .refused
            .keys()
            .filter(|k| *k != "circuit-denied" && *k != "reservation-denied")
            .collect();
        reasons.sort_by(|a, b| snap.refused[*b].cmp(&snap.refused[*a]).then(a.cmp(b)));
        for k in reasons {
            let n = snap.refused[k];
            hit += n;
            let label = refusal_label(k).map_or_else(|| k.clone(), String::from);
            v.refused.push(Refusal {
                label,
                count: num(n),
            });
        }
        v.limits_hit = num(hit);
        let (w, note) = health_words(&snap.health.state);
        v.health = w;
        v.health_note = note;
        v.health_state = snap.health.state.clone();
        v.health_load = format!("{}%", snap.health.load);
        let c = &snap.conns;
        v.conns = num(c.open);
        v.conns_max = num(c.budget);
        v.conns_detail = format!(
            "{} in, {} out; {} still saying who they are (of {})",
            num(c.inbound),
            num(c.outbound),
            num(c.unidentified),
            num(c.unidentified_max)
        );
        if c.memory_max > 0 {
            v.memory = format!("{:.1} MiB of {} MiB", c.memory_mib, c.memory_max);
        }
        v.limits = limit_rows(
            &snap.networks,
            snap.refused.get("busy").copied().unwrap_or(0),
        );
        for r in &snap.registered {
            v.registered.push(ServerRow {
                id: r.id.clone(),
                devices: num(r.devices),
                circuits: num(r.circuits),
                carried: fmt_bytes(r.bytes),
                refusal: match &r.last_refusal {
                    Some(f) => format!(
                        "{} ({} ago)",
                        refusal_label(&f.reason).unwrap_or(&f.reason),
                        fmt_dur(dur_between(now, f.at))
                    ),
                    None => "None".into(),
                },
                renews: fmt_dur(dur_between(r.until, now)),
            });
        }
        v.blocked = snap
            .blocked
            .iter()
            .map(|id| BlockedRow { id: id.clone() })
            .collect();
        v
    }

    pub(super) fn status_page(&self, req: &Req, c: &Signed) -> Resp {
        let mut p = Page::new("Status", "status");
        let q = parse_form(req.query.as_bytes());
        match form_get(&q, "server") {
            "" => {}
            m if m.starts_with("stopped-") => {
                p.flash = format!("Stopped serving {}.", &m["stopped-".len()..])
            }
            m if m.starts_with("serving-") => {
                p.flash = format!("Serving {} again.", &m["serving-".len()..])
            }
            _ => {}
        }
        p.data = minijinja::Value::from(minijinja::value::Serde(self.status_view()));
        self.render(req, "status", 200, p, Some(&c.sess))
    }

    pub(super) fn api_status(&self) -> Resp {
        let mut r = Resp::new(200);
        r.set("content-type", "application/json");
        let mut b = serde_json::to_vec(&self.status_view()).unwrap_or_default();
        b.push(b'\n');
        r.body = b;
        r
    }

    // ---- health ----

    fn ports(&self) -> Vec<PortRow> {
        let c = self.cfg();
        let p = self.src.snapshot().port.to_string();
        let mut out = vec![
            PortRow {
                port: p.clone(),
                proto: "UDP",
                use_: "QUIC: what servers and apps use first",
                public: true,
            },
            PortRow {
                port: p,
                proto: "TCP",
                use_: "For networks that let no UDP out",
                public: true,
            },
        ];
        if !c.http.is_empty() {
            out.push(PortRow {
                port: port_of(&c.http),
                proto: "TCP",
                use_: "Health, metrics and /info: keep it to this machine",
                public: false,
            });
        }
        if !c.admin.listen.is_empty() {
            out.push(PortRow {
                port: port_of(&c.admin.listen),
                proto: "TCP",
                use_: "This admin page: keep it to this machine",
                public: false,
            });
        }
        out
    }

    pub(super) fn health_page(&self, req: &Req, c: &Signed) -> Resp {
        let snap = self.src.snapshot();
        let cfg = self.cfg();
        let mut checks: Vec<Check> = vec![];
        let ck = |state, title: &str, detail: &str| Check {
            state,
            title: title.into(),
            detail: detail.into(),
        };
        if snap.ready {
            checks.push(ck(
                "ok",
                "Listening",
                &format!("On port {}, UDP (QUIC) and TCP.", snap.port),
            ));
        } else {
            checks.push(ck(
                "bad",
                "Not listening yet",
                "The relay hasn't opened its port. The log says why.",
            ));
        }
        if !snap.addrs.is_empty()
            && snap.addrs.iter().any(|a| is_reachable(a))
            && cfg.announce.is_empty()
        {
            checks.push(ck(
                "ok",
                "Public address found",
                "Servers are told the addresses below. If they are wrong, set WITTYRELAY_ADDRESS.",
            ));
        } else if !cfg.announce.is_empty() {
            checks.push(ck(
                "ok",
                "Public address set",
                "Servers are told the addresses below.",
            ));
        } else if cfg.allow_private {
            checks.push(ck("info", "No public address set", "Fine for a relay on a home or office network. For the internet, set WITTYRELAY_ADDRESS."));
        } else {
            checks.push(ck("warn", "No public address set", "Set WITTYRELAY_ADDRESS to your public IP or name. Without it servers are told what this machine sees, which in Docker or behind a router is a private address."));
        }
        let (word, note) = health_words(&snap.health.state);
        match snap.health.state.as_str() {
            "ok" => checks.push(ck(
                "ok",
                &format!("Servers are told: {word}"),
                &format!("Load {}%. {note}", snap.health.load),
            )),
            "busy" | "full" => checks.push(ck(
                "warn",
                &format!("Servers are told: {word}"),
                &format!(
                    "Load {}%. {note} Raise the limits in Settings if this machine has room.",
                    snap.health.load
                ),
            )),
            _ => {}
        }
        if cfg.access == "open" {
            checks.push(ck("info", "Open to any server", "Any server may register. Each is still limited, and only reaches devices it lists."));
        } else {
            let n = self.src.codes().len();
            checks.push(ck(
                "ok",
                "Only for servers with a code",
                &format!(
                    "{n} relay code{} given out. Nobody else can use this relay.",
                    plural(n as i64)
                ),
            ));
        }
        let path = self.config_path();
        if !path.as_os_str().is_empty() {
            let dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if writable(dir) {
                checks.push(ck(
                    "ok",
                    "Settings can be saved",
                    &format!("Saved to {}.", path.display()),
                ));
            } else {
                checks.push(ck(
                    "warn",
                    "Settings can't be saved",
                    &format!(
                        "{} can't be written. Change settings there or in the environment.",
                        path.display()
                    ),
                ));
            }
        }
        if cfg.metrics_token.is_empty() && !cfg.http.is_empty() && !loopback_listen(&cfg.http) {
            checks.push(ck("info", "Metrics need no token", &format!("Anyone who reaches port {} can read them. Keep that port to this machine, or set WITTYRELAY_METRICS_TOKEN.", port_of(&cfg.http))));
        }
        match self.restart_waiting() {
            Err(e) => checks.push(ck(
                "bad",
                "The configuration file has a problem",
                &format!("At the next start the relay would refuse it: {e}"),
            )),
            Ok(true) => checks.push(ck(
                "warn",
                "Restart to apply saved settings",
                "systemctl restart wittyrelay, or docker compose restart wittyrelay.",
            )),
            Ok(false) => {}
        }
        let recent = self.log().ring().recent();
        let now = self.now();
        let hour = recent
            .iter()
            .filter(|e| dur_between(now, e.time) < Duration::from_secs(3600))
            .count() as i64;
        if hour == 0 {
            checks.push(ck("ok", "No warnings in the last hour", ""));
        } else {
            checks.push(ck(
                "warn",
                &format!(
                    "{hour} warning{} or error{} in the last hour",
                    plural(hour),
                    plural(hour)
                ),
                "Listed below.",
            ));
        }
        let mut v = HealthView {
            checks,
            id: snap.id.clone(),
            addrs: snap.addrs.clone(),
            ports: self.ports(),
            errors: vec![],
        };
        for e in &recent {
            let mut d = e.reason.clone();
            if !e.err.is_empty() {
                d = format!("{d} {}", e.err).trim().to_string();
            }
            v.errors.push(LogLine {
                time: fmt_log_time(e.time),
                level: e.level.to_lowercase(),
                message: e.message.clone(),
                detail: d,
            });
        }
        let mut p = Page::new("Health", "health");
        p.data = minijinja::Value::from(minijinja::value::Serde(&v));
        self.render(req, "health", 200, p, Some(&c.sess))
    }

    // ---- connect a server ----

    pub(super) fn connect_page(&self, req: &Req, c: &Signed) -> Resp {
        self.connect_view(req, c, 200, "")
    }

    fn connect_view(&self, req: &Req, c: &Signed, status: u16, error: &str) -> Resp {
        let q = parse_form(req.query.as_bytes());
        let mut p = Page::new("Connect a server", "connect");
        p.error = error.into();
        let codes = self.src.codes();
        let mut shown = None;
        if let Some(code) = codes.iter().find(|k| k.id == form_get(&q, "show")) {
            match self.src.code(&code.id) {
                Ok(text) => {
                    shown = Some(ShownCode {
                        name: code.name.clone(),
                        qr: crate::code::qr_svg(&text).unwrap_or_default(),
                        text,
                    })
                }
                Err(e) => p.error = e,
            }
        }
        let v = ConnectView {
            welcome: form_has(&q, "welcome"),
            addrs: self.src.snapshot().addrs,
            open: self.cfg().access == "open",
            ports: self.ports(),
            codes: codes
                .iter()
                .map(|k| CodeRow {
                    id: k.id.clone(),
                    name: k.name.clone(),
                    servers: format!("{} of {}", k.servers, k.most),
                })
                .collect(),
            shown,
            taken: form_has(&q, "taken"),
        };
        p.data = minijinja::Value::from(minijinja::value::Serde(&v));
        self.render(req, "connect", status, p, Some(&c.sess))
    }

    /// Makes a code and shows it.
    pub(super) fn code_new(&self, req: &Req, c: &Signed) -> Resp {
        let Ok(servers) = form_get(&c.form, "servers").trim().parse::<u32>() else {
            return self.connect_view(req, c, 422, "How many servers? A number from 1 to 1000.");
        };
        match self.src.make_code(form_get(&c.form, "name"), servers) {
            Ok(id) => {
                self.log().info("admin made a relay code", &[("code", &id)]);
                Resp::redirect(303, &format!("/connect?show={id}"))
            }
            Err(e) => self.connect_view(req, c, 422, &e),
        }
    }

    /// Takes a code back.
    pub(super) fn code_take_back(&self, req: &Req, c: &Signed) -> Resp {
        let id = form_get(&c.form, "id").trim().to_string();
        if let Err(e) = self.src.take_back(&id) {
            return self.connect_view(req, c, 422, &e);
        }
        self.log()
            .info("admin took a relay code back", &[("code", &id)]);
        Resp::redirect(303, "/connect?taken=1")
    }

    // ---- settings ----

    fn settings_fields(&self, cur: &Settings) -> Vec<Group> {
        let env = settings_from_env(&|k| self.env_get(k));
        let envf = |n: &str| env.get(n).cloned().unwrap_or_default();
        let n =
            |name: &str, label: &str, hint: &str, unit: &str, v: i64, min: &str, max: &str| Field {
                name: name.into(),
                label: label.into(),
                hint: hint.into(),
                unit: unit.into(),
                value: v.to_string(),
                kind: "number",
                min: min.into(),
                max: max.into(),
                env: envf(name),
                ..Default::default()
            };
        vec![
            Group {
                title: "Bandwidth",
                hint: "Told to every server before it uses the relay. 0 means no limit.",
                fields: vec![
                    n(
                        "kbps",
                        "Speed per connection",
                        "Each way. At least 100 when set.",
                        "kbit/s",
                        cur.kbps,
                        "0",
                        "10000000",
                    ),
                    n(
                        "totalKbps",
                        "Speed for everything together",
                        "Each way, all connections at once.",
                        "kbit/s",
                        cur.total_kbps,
                        "0",
                        "100000000",
                    ),
                    n(
                        "maxHeight",
                        "Picture height streams keep to",
                        "Servers send video no taller than this through the relay. 144 to 4320, or 0 for any.",
                        "pixels",
                        cur.max_height,
                        "0",
                        "4320",
                    ),
                    n(
                        "dataMiB",
                        "Data per connection",
                        "Each way. Past it the device opens a new connection.",
                        "MiB",
                        cur.data_mib,
                        "0",
                        "1048576",
                    ),
                    n(
                        "minutes",
                        "Time per connection",
                        "Past it the device opens a new connection.",
                        "minutes",
                        cur.minutes,
                        "0",
                        "10080",
                    ),
                ],
            },
            Group {
                title: "Connections",
                hint: "How many the relay takes at once.",
                fields: vec![
                    n(
                        "servers",
                        "Servers",
                        "Registered at once.",
                        "servers",
                        cur.servers,
                        "1",
                        "100000",
                    ),
                    n(
                        "circuits",
                        "Connections per server",
                        "Devices connected to one server through the relay at once.",
                        "connections",
                        cur.circuits,
                        "1",
                        "1024",
                    ),
                    n(
                        "devicesPerServer",
                        "Devices a server may list",
                        "Only listed devices reach a server.",
                        "devices",
                        cur.devices_per_server,
                        "1",
                        "1024",
                    ),
                ],
            },
            Group {
                title: "Per address",
                hint: "Against one address taking the whole relay.",
                fields: vec![
                    n(
                        "perIP",
                        "Servers from one IP address",
                        "",
                        "servers",
                        cur.per_ip,
                        "1",
                        "100000",
                    ),
                    n(
                        "registerPerMinute",
                        "Registrations from one IP address",
                        "Renewals count too.",
                        "a minute",
                        cur.register_per_minute,
                        "1",
                        "10000",
                    ),
                ],
            },
            Group {
                title: "About this relay",
                hint: "Shown to server owners before they use it.",
                fields: vec![
                    Field {
                        name: "name".into(),
                        label: "Name".into(),
                        kind: "text",
                        value: cur.name.clone(),
                        max_len: 60,
                        env: envf("name"),
                        ..Default::default()
                    },
                    Field {
                        name: "note".into(),
                        label: "Note".into(),
                        hint: "Who runs it and for whom.".into(),
                        kind: "textarea",
                        value: cur.note.clone(),
                        max_len: 280,
                        env: envf("note"),
                        ..Default::default()
                    },
                ],
            },
            Group {
                title: "Logging",
                hint: "",
                fields: vec![Field {
                    name: "logLevel".into(),
                    label: "Log level".into(),
                    hint: "Applies at once. Warnings and errors also show on Health.".into(),
                    kind: "select",
                    value: cur.log_level.clone(),
                    options: vec!["debug", "info", "warn", "error"],
                    env: envf("logLevel"),
                    ..Default::default()
                }],
            },
        ]
    }

    /// Whether the relay would start with other settings than it runs with:
    /// saved here, or changed in the file by hand.
    fn restart_waiting(&self) -> Result<bool, String> {
        let next = self.load_cfg()?;
        let mut a = Settings::of(&next);
        let mut b = Settings::of(&self.cfg());
        a.log_level.clear();
        b.log_level.clear();
        Ok(a != b)
    }

    fn settings_data(&self, cur: &Settings) -> SettingsView {
        let mut v = SettingsView {
            groups: self.settings_fields(cur),
            config_path: self.config_path().display().to_string(),
            ..Default::default()
        };
        match self.restart_waiting() {
            Ok(p) => v.pending = p,
            Err(e) => v.load_err = e,
        }
        v
    }

    fn current_settings(&self) -> Settings {
        let mut cur = Settings::of(&self.cfg());
        if let Ok(next) = self.load_cfg() {
            cur = Settings::of(&next);
        }
        cur.log_level = self.log().level().name().to_lowercase();
        cur
    }

    pub(super) fn settings_page(&self, req: &Req, c: &Signed) -> Resp {
        let cur = self.current_settings();
        let mut v = self.settings_data(&cur);
        let q = parse_form(req.query.as_bytes());
        v.saved = form_has(&q, "saved");
        v.applied = form_get(&q, "saved") == "now";
        v.pw_changed = form_has(&q, "password");
        let mut p = Page::new("Settings", "settings");
        p.data = minijinja::Value::from(minijinja::value::Serde(&v));
        self.render(req, "settings", 200, p, Some(&c.sess))
    }

    pub(super) fn settings_post(&self, req: &Req, c: &Signed) -> Resp {
        let f = &c.form;
        let mut next = self.current_settings();
        let env = settings_from_env(&|k| self.env_get(k));
        let mut bad: Vec<&str> = vec![];
        let mut num_field = |name: &'static str, to: &mut i64| {
            if env.contains_key(name) || !form_has(f, name) {
                return;
            }
            match form_get(f, name).trim().parse::<i64>() {
                Ok(v) => *to = v,
                Err(_) => bad.push(name),
            }
        };
        num_field("kbps", &mut next.kbps);
        num_field("totalKbps", &mut next.total_kbps);
        num_field("maxHeight", &mut next.max_height);
        num_field("dataMiB", &mut next.data_mib);
        num_field("minutes", &mut next.minutes);
        num_field("servers", &mut next.servers);
        num_field("circuits", &mut next.circuits);
        num_field("perIP", &mut next.per_ip);
        num_field("registerPerMinute", &mut next.register_per_minute);
        num_field("devicesPerServer", &mut next.devices_per_server);
        let str_field = |name: &str, to: &mut String| {
            if !env.contains_key(name) && form_has(f, name) {
                *to = form_get(f, name).to_string();
            }
        };
        str_field("name", &mut next.name);
        str_field("note", &mut next.note);
        str_field("logLevel", &mut next.log_level);

        let fail = |code: u16, msg: &str| {
            let v = self.settings_data(&next);
            let mut p = Page::new("Settings", "settings");
            p.error = msg.into();
            p.data = minijinja::Value::from(minijinja::value::Serde(&v));
            self.render(req, "settings", code, p, Some(&c.sess))
        };
        if !bad.is_empty() {
            return fail(422, &format!("Not a whole number: {}.", bad.join(", ")));
        }
        let path = self.config_path();
        let run = match save_settings(&path, &next, &|k| self.env_get(k)) {
            Ok(r) => r,
            Err(SaveError::ReadOnly(e)) => {
                self.log().warn(
                    "admin settings: the configuration file can't be written",
                    &[("err", &e)],
                );
                return fail(
                    409,
                    &format!(
                        "The configuration file can't be written: {}. Change it there, or in the environment, and restart the relay.",
                        path.display()
                    ),
                );
            }
            Err(e) => return fail(422, &format!("Not saved: {e}.")),
        };
        self.log().info(
            "admin settings saved",
            &[("path", &path.display().to_string())],
        );
        // Limits, keys, name and note apply to what comes next; what is open keeps its own.
        match self.src.apply(&run) {
            Ok(now) => self.o.lock().unwrap().config = now,
            Err(e) => self
                .log()
                .warn("admin settings saved but not applied", &[("err", &e)]),
        }
        let mut saved = "1";
        let lv = Level::of(&run.log_level);
        if lv != self.log().level() {
            self.log().set_level(lv);
            self.log()
                .info("log level changed", &[("level", &lv.name().to_lowercase())]);
        }
        if let Ok(false) = self.restart_waiting() {
            saved = "now";
        }
        Resp::redirect(303, &format!("/settings?saved={saved}"))
    }

    /// Stops serving a server, or serves it again: its short ID is the form's `id`.
    pub(super) fn server_post(&self, req: &Req, c: &Signed, block: bool) -> Resp {
        let id = form_get(&c.form, "id").trim().to_string();
        if let Err(e) = self.src.block(&id, block) {
            let mut p = Page::new("Status", "status");
            p.error = e;
            p.data = minijinja::Value::from(minijinja::value::Serde(self.status_view()));
            return self.render(req, "status", 422, p, Some(&c.sess));
        }
        self.log().info(
            if block {
                "admin stopped serving a server"
            } else {
                "admin serves a server again"
            },
            &[("server", &id)],
        );
        let what = if block { "stopped" } else { "serving" };
        Resp::redirect(303, &format!("/status?server={what}-{id}"))
    }

    pub(super) async fn password_post(&self, req: &Req, c: &Signed) -> Resp {
        let f = &c.form;
        let cur = self.current_settings();
        let fail = |code: u16, msg: &str| {
            let mut v = self.settings_data(&cur);
            v.pw_error = msg.into();
            let mut p = Page::new("Settings", "settings");
            p.data = minijinja::Value::from(minijinja::value::Serde(&v));
            self.render(req, "settings", code, p, Some(&c.sess))
        };
        let who = client_key(req);
        if let Some(wait) = self.lim.blocked(&who) {
            return fail(429, &too_many(wait));
        }
        let dir = self.data_dir();
        let ok = match auth::read_hash(&dir) {
            Ok(h) => auth::check_password_async(h, form_get(f, "current").to_string()).await,
            Err(_) => false,
        };
        if !ok {
            self.lim.failed(&who);
            self.log().warn(
                "admin password change: wrong current password",
                &[("reason", "password")],
            );
            return fail(401, "That isn't the current password.");
        }
        let pw = form_get(f, "password").to_string();
        let msg = auth::check_new_password(&pw, form_get(f, "again"));
        if !msg.is_empty() {
            return fail(422, &msg);
        }
        let hash = auth::hash_password_async(pw).await;
        if let Err(e) = auth::write_hash(&dir, &hash) {
            self.log()
                .error("the admin password couldn't be kept", &[("err", &e)]);
            return fail(500, "The password couldn't be saved in the data directory.");
        }
        self.lim.succeeded(&who);
        self.sess.end_all_but(&c.token);
        self.log().info(
            "the admin password was changed; other browsers are signed out",
            &[],
        );
        Resp::redirect(303, "/settings?password=1#password")
    }
}

fn loopback_listen(hostport: &str) -> bool {
    let Some((h, _)) = split_host_port(hostport) else {
        return false;
    };
    h == "localhost"
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Whether an address the relay hands out can be reached from the internet: a name, or a public IP.
fn is_reachable(addr: &str) -> bool {
    let Ok(addr) = addr.parse::<libp2p::Multiaddr>() else {
        return false;
    };
    match crate::registry::ip_of(&addr) {
        Some(ip) => crate::registry::is_public(ip),
        None => addr.to_string().starts_with("/dns"),
    }
}

fn writable(dir: &Path) -> bool {
    let p = dir.join(format!(".wittyrelay-check-{}", random_token(6)));
    match std::fs::File::create(&p) {
        Ok(_) => {
            let _ = std::fs::remove_file(&p);
            true
        }
        Err(_) => false,
    }
}

fn port_of(hostport: &str) -> String {
    split_host_port(hostport).map_or_else(|| hostport.to_string(), |(_, p)| p)
}

// ---- formatting ----

pub fn plural(n: i64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub fn num(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut b = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            b.push(',');
        }
        b.push(c);
    }
    if n < 0 { format!("-{b}") } else { b }
}

fn trim_zero(s: String) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

pub fn fmt_bits(bps: f64) -> String {
    if bps < 1.0 {
        "0 Mbit/s".into()
    } else if bps < 1e6 {
        format!("{:.0} kbit/s", bps / 1e3)
    } else if bps < 1e9 {
        format!("{} Mbit/s", trim_zero(format!("{:.1}", bps / 1e6)))
    } else {
        format!("{} Gbit/s", trim_zero(format!("{:.2}", bps / 1e9)))
    }
}

pub fn fmt_bytes(n: i64) -> String {
    let f = n as f64;
    if f < (1u64 << 20) as f64 {
        format!("{} KiB", trim_zero(format!("{:.1}", f / 1024.0)))
    } else if f < (1u64 << 30) as f64 {
        format!(
            "{} MiB",
            trim_zero(format!("{:.1}", f / (1u64 << 20) as f64))
        )
    } else if f < (1u64 << 40) as f64 {
        format!(
            "{} GiB",
            trim_zero(format!("{:.2}", f / (1u64 << 30) as f64))
        )
    } else {
        format!(
            "{} TiB",
            trim_zero(format!("{:.2}", f / (1u64 << 40) as f64))
        )
    }
}

pub fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else if s < 48 * 3600 {
        format!("{} h {} min", s / 3600, (s / 60) % 60)
    } else {
        format!("{} days {} h", s / 3600 / 24, (s / 3600) % 24)
    }
}

/// What each health state means, as the status page shows it.
pub fn health_words(state: &str) -> (String, String) {
    let (w, n) = match state {
        "ok" => ("OK", "Room for more servers and connections."),
        "busy" => (
            "Busy",
            "Most of what the relay allows is in use. Servers are told it's busy.",
        ),
        "full" => (
            "Full",
            "No more servers can register. Those registered keep their place.",
        ),
        "starting" => ("Starting", "The relay isn't listening yet."),
        other => return (other.to_string(), String::new()),
    };
    (w.into(), n.into())
}

/// The per-network limits, with the busiest network or address now. `busy` is
/// how many registrations were refused for coming too often.
pub fn limit_rows(n: &crate::health::NetworkUse, busy: i64) -> Vec<LimitRow> {
    let of = |at: i64, with: i64, what: &str| format!("{} of {} {what}", num(at), num(with));
    vec![
        LimitRow {
            label: "Servers from one network (an IPv4 address, or an IPv6 /64)".into(),
            allowed: num(n.servers_max),
            busiest: num(n.busiest_servers),
            at_limit: of(n.servers_at_max, n.with_servers, "networks with servers"),
        },
        LimitRow {
            label: "Connections from one address (an IPv4 address, or an IPv6 /56)".into(),
            allowed: num(n.conns_max),
            busiest: num(n.busiest_conns),
            at_limit: of(n.conns_at_max, n.with_conns, "addresses connected"),
        },
        LimitRow {
            label: "Registrations from one network a minute".into(),
            allowed: num(n.register_per_minute),
            busiest: "–".into(),
            at_limit: format!("{} refused since start", num(busy)),
        },
        LimitRow {
            label: "New connections from one address".into(),
            allowed: format!(
                "{} at once, then {} a second",
                num(n.new_conn_burst),
                n.new_conn_per_sec
            ),
            busiest: "–".into(),
            at_limit: "–".into(),
        },
    ]
}

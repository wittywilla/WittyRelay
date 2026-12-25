// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The owner's page of a relay for everybody.

use serde::Serialize;

use crate::httpd::{Req, Resp, parse_form};
use crate::public::{GB, Now, Public};

use super::pages::{Page, num};
use super::*;

#[derive(Serialize)]
struct Bar {
    x: usize,
    y: i64,
    h: i64,
    title: String,
}

#[derive(Serialize)]
struct RowView {
    id: String,
    tail: String,
    bytes: String,
    circuits: String,
    speed: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextField {
    name: &'static str,
    label: &'static str,
    hint: &'static str,
    max_len: usize,
    value: String,
}

#[derive(Serialize)]
struct NumberField {
    name: &'static str,
    label: &'static str,
    unit: String,
    hint: &'static str,
    value: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    on: bool,
    set: Public,
    address: String,
    says: &'static str,
    saved: &'static str,
    alarms: Vec<String>,
    servers: String,
    servers_max: String,
    known: String,
    used: String,
    most: String,
    part: i64,
    forecast: String,
    left: String,
    cost: String,
    forecast_cost: String,
    slowed: String,
    days: Vec<Bar>,
    days_wide: usize,
    last_day: usize,
    top: String,
    rows: Vec<RowView>,
    shown: usize,
    more: bool,
    blocked: Vec<String>,
    /// The blocked keys, one on each line, without the addresses: those are nobody else's business.
    keys: String,
    texts: Vec<TextField>,
    numbers: Vec<NumberField>,
    code: String,
    page: String,
}

/// An amount in the units providers count in.
fn amount(bytes: i64) -> String {
    let gb = bytes as f64 / GB as f64;
    match bytes {
        0 => "0 GB".into(),
        b if b < GB / 10 => "under 0.1 GB".into(),
        _ if gb >= 9_999.5 => format!("{:.1} TB", gb / 1000.0),
        _ if gb >= 99.5 => format!("{gb:.0} GB"),
        _ => {
            let text = format!("{gb:.1}");
            format!("{} GB", text.strip_suffix(".0").unwrap_or(&text))
        }
    }
}

fn price(v: f64) -> String {
    let text = format!("{v:.2}");
    text.strip_suffix(".00").map_or(text.clone(), str::to_owned)
}

/// The last letters of a key: what its owner and the relay's can compare.
fn tail(id: &str) -> String {
    let skip = id.chars().count().saturating_sub(12);
    id.chars().skip(skip).collect()
}

fn view(now: Now, servers_max: i64, state_port: &str, saved: &'static str) -> View {
    let (set, far) = (now.set, now.so_far);
    let most = set.total_gb * GB;
    let tallest = far.days.iter().copied().max().unwrap_or(0);
    let days = far.days.iter().enumerate().map(|(i, bytes)| {
        let h = if tallest > 0 {
            (*bytes * 96 / tallest).max(i64::from(*bytes > 0))
        } else {
            0
        };
        Bar {
            x: i * 10 + 1,
            y: 100 - h,
            h,
            title: format!("{}: {}", i + 1, amount(*bytes)),
        }
    });
    let costs = set.rent > 0.0 || set.per_tb > 0.0;
    let money = |v: f64| {
        if costs {
            format!("{} {v:.2}", set.currency)
        } else {
            String::new()
        }
    };
    let text = |name, label, hint, max_len, value: &str| TextField {
        name,
        label,
        hint,
        max_len,
        value: value.to_owned(),
    };
    let number = |name, label, unit: &str, hint, value: String| NumberField {
        name,
        label,
        unit: unit.to_owned(),
        hint,
        value,
    };
    let place = now.places.first().cloned().unwrap_or_default();
    View {
        on: set.on,
        address: if set.address.is_empty() {
            place.clone()
        } else {
            set.address.clone()
        },
        says: if set.stopped {
            "It is stopped."
        } else if far.introductions {
            "It only introduces devices to servers until next month."
        } else if set.closed {
            "It takes no new servers."
        } else {
            "It takes new servers."
        },
        saved,
        alarms: now.alarms,
        servers: num(now.servers as i64),
        servers_max: num(servers_max),
        known: num(far.servers as i64),
        used: amount(far.bytes),
        most: if most > 0 {
            amount(most)
        } else {
            String::new()
        },
        part: if most > 0 {
            (far.bytes.saturating_mul(100) / most).clamp(0, 100)
        } else {
            0
        },
        forecast: amount(far.forecast),
        left: match far.left {
            0 => "on its last day".into(),
            1 => "1 day to go".into(),
            n => format!("{n} days to go"),
        },
        cost: money(far.cost),
        forecast_cost: money(far.forecast_cost),
        slowed: num(far.slowed as i64),
        days_wide: (far.days.len() + far.left.max(0) as usize).max(28) * 10,
        last_day: (far.days.len() + far.left.max(0) as usize).max(28),
        top: if tallest > 0 {
            amount(tallest)
        } else {
            String::new()
        },
        days: days.collect(),
        shown: now.rows.len(),
        more: now.servers > now.rows.len(),
        rows: now
            .rows
            .into_iter()
            .map(|r| RowView {
                tail: tail(&r.id),
                bytes: amount(r.bytes),
                circuits: num(r.circuits),
                speed: if r.by_code {
                    "Full, came with a code"
                } else if r.slow {
                    "Slowed"
                } else {
                    "Full"
                },
                id: r.id,
            })
            .collect(),
        keys: {
            let keys = now
                .blocked
                .iter()
                .filter(|b| b.parse::<std::net::IpAddr>().is_err());
            keys.cloned().collect::<Vec<_>>().join("\n")
        },
        blocked: now.blocked,
        texts: vec![
            text(
                "name",
                "Name",
                "In the list servers choose from.",
                60,
                &set.name,
            ),
            text(
                "contact",
                "Contact",
                "An e-mail address or a page, also to report misuse.",
                200,
                &set.contact,
            ),
            text(
                "region",
                "Place",
                "Such as Frankfurt. Servers find the nearest one by themselves.",
                60,
                &set.region,
            ),
            text(
                "address",
                "Address",
                "This computer's public address or name.",
                200,
                &set.address,
            ),
            text(
                "rules",
                "Rules",
                "The page with the rules of use, beginning with https://",
                200,
                &set.rules,
            ),
            text(
                "privacy",
                "Privacy",
                "The page that says what happens with people's data, beginning with https://",
                200,
                &set.privacy,
            ),
        ],
        numbers: vec![
            number(
                "monthGb",
                "Each server, a month",
                "GB",
                "At full speed. After that it is slowed, not cut off.",
                set.month_gb.to_string(),
            ),
            number(
                "slowKbps",
                "Speed after that",
                "kbit/s",
                "500 is enough for music and for finding a direct way.",
                set.slow_kbps.to_string(),
            ),
            number(
                "totalGb",
                "The whole relay, a month",
                "GB",
                "After that it only introduces devices to servers. 0: no limit, and no limit to the bill.",
                set.total_gb.to_string(),
            ),
            number(
                "rent",
                "The computer costs",
                &format!("{} a month", set.currency),
                "What you pay whether it is used or not.",
                price(set.rent),
            ),
            number(
                "includedGb",
                "Traffic in that price",
                "GB a month",
                "On your provider's page. 0 when all traffic is paid for apart.",
                set.included_gb.to_string(),
            ),
            number(
                "perTb",
                "Each TB more costs",
                &set.currency,
                "Only what leaves the computer counts at most providers.",
                price(set.per_tb),
            ),
            number(
                "currency",
                "Currency",
                "",
                "Three letters, such as EUR.",
                set.currency.clone(),
            ),
        ],
        page: if place.is_empty() || state_port.is_empty() {
            String::new()
        } else {
            let host = if place.contains(':') {
                format!("[{place}]")
            } else {
                place
            };
            match state_port {
                "80" => format!("http://{host}/"),
                p => format!("http://{host}:{p}/"),
            }
        },
        code: now.code,
        set,
    }
}

impl Server {
    pub(super) fn public_page(&self, req: &Req, c: &Signed) -> Resp {
        let q = parse_form(req.query.as_bytes());
        let saved = match form_get(&q, "done") {
            "saved" => "Saved.",
            "blocked" => "Blocked: cut off, and kept out.",
            "unblocked" => "It may use the relay again.",
            "on" => {
                "This relay is open to everybody now. Give it a place, its prices and its two pages below."
            }
            _ => "",
        };
        self.public_view(req, c, 200, "", saved, None)
    }

    fn public_view(
        &self,
        req: &Req,
        c: &Signed,
        code: u16,
        error: &str,
        saved: &'static str,
        typed: Option<Public>,
    ) -> Resp {
        let Some(mut now) = self.src.public() else {
            return Resp::error(404, "This relay can't be opened to everybody.");
        };
        if let Some(typed) = typed {
            // Whether it is on stays what it is: what was typed wasn't taken.
            now.set = Public {
                on: now.set.on,
                ..typed
            };
        }
        let cfg = self.cfg();
        let port = split_host_port(&cfg.state)
            .map(|(_, p)| p)
            .unwrap_or_default();
        let mut p = Page::new("Public relay", "public");
        p.error = error.into();
        p.data = minijinja::Value::from(minijinja::value::Serde(&view(
            now,
            cfg.limits.servers,
            &port,
            saved,
        )));
        self.render(req, "public", code, p, Some(&c.sess))
    }

    pub(super) fn public_post(&self, req: &Req, c: &Signed) -> Resp {
        let Some(now) = self.src.public() else {
            return Resp::error(404, "This relay can't be opened to everybody.");
        };
        let (f, was) = (&c.form, now.set.on);
        let mut set = now.set;
        set.on |= form_has(f, "on");
        for (name, to) in [
            ("name", &mut set.name),
            ("contact", &mut set.contact),
            ("region", &mut set.region),
            ("address", &mut set.address),
            ("rules", &mut set.rules),
            ("privacy", &mut set.privacy),
            ("message", &mut set.message),
            ("currency", &mut set.currency),
        ] {
            if form_has(f, name) {
                *to = form_get(f, name).trim().replace(['\r', '\n'], " ");
            }
        }
        let mut wrong = "";
        for (name, what, to) in [
            ("monthGb", "Each server, a month", &mut set.month_gb),
            ("slowKbps", "Speed after that", &mut set.slow_kbps),
            ("totalGb", "The whole relay, a month", &mut set.total_gb),
            ("includedGb", "Traffic in that price", &mut set.included_gb),
        ] {
            if form_has(f, name) {
                match form_get(f, name).trim().parse() {
                    Ok(n) => *to = n,
                    Err(_) => wrong = what,
                }
            }
        }
        for (name, what, to) in [
            ("rent", "The computer costs", &mut set.rent),
            ("perTb", "Each TB more costs", &mut set.per_tb),
        ] {
            if form_has(f, name) {
                match form_get(f, name).trim().replace(',', ".").parse() {
                    Ok(n) => *to = n,
                    Err(_) => wrong = what,
                }
            }
        }
        if !wrong.is_empty() {
            return self.public_view(
                req,
                c,
                422,
                &format!("{wrong}: that isn't a number."),
                "",
                Some(set),
            );
        }
        match self.src.set_public(set.clone()) {
            Ok(cfg) => {
                self.set_running(cfg);
                Resp::redirect(
                    303,
                    if was {
                        "/public?done=saved"
                    } else {
                        "/public?done=on"
                    },
                )
            }
            Err(e) => self.public_view(req, c, 422, &e, "", Some(set)),
        }
    }

    pub(super) fn public_switch(&self, req: &Req, c: &Signed) -> Resp {
        let Some(now) = self.src.public() else {
            return Resp::error(404, "This relay can't be opened to everybody.");
        };
        let mut set = now.set;
        match form_get(&c.form, "do") {
            "close" => set.closed = true,
            "open" => set.closed = false,
            "stop" => set.stopped = true,
            "start" => set.stopped = false,
            "off" => set.on = false,
            _ => return Resp::error(400, "There is no such switch."),
        }
        match self.src.set_public(set) {
            Ok(cfg) => {
                self.set_running(cfg);
                Resp::redirect(303, "/public?done=saved")
            }
            Err(e) => self.public_view(req, c, 422, &e, "", None),
        }
    }

    pub(super) fn public_block(&self, req: &Req, c: &Signed, block: bool) -> Resp {
        let both = form_get(&c.form, "both");
        let who = if both.is_empty() {
            form_get(&c.form, "who")
        } else {
            both
        };
        for (done, one) in who
            .split([',', '\n', '\r', ' '])
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .enumerate()
        {
            if let Err(e) = self.src.block_named(one, block, !both.is_empty()) {
                let e = if done > 0 {
                    format!("{done} were blocked, then: {one}: {e}")
                } else {
                    format!("{one}: {e}")
                };
                return self.public_view(req, c, 422, &e, "", None);
            }
        }
        Resp::redirect(
            303,
            if block {
                "/public?done=blocked"
            } else {
                "/public?done=unblocked"
            },
        )
    }
}

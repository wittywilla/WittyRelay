// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The page everybody may see of a public relay: whether it works, how full it is, who runs it and how to report
//! misuse. It takes nothing in, so it is served as plain HTTP beside the relay's own port.

use std::sync::Arc;

use crate::httpd::{Handler, Req, Resp};
use crate::service::Core;

fn safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

fn link(to: &str) -> String {
    let shown = safe(to);
    if to.starts_with("https://") {
        format!("<a href=\"{shown}\" rel=\"noopener noreferrer\">{shown}</a>")
    } else if to.contains('@') && !to.contains(char::is_whitespace) {
        format!("<a href=\"mailto:{shown}\">{shown}</a>")
    } else {
        shown
    }
}

const CSS: &str = "
:root{color-scheme:light dark;--bg:#f4f5f8;--card:#fff;--fg:#15171c;--fg2:#4a5160;--line:#dadfe7;--ok:#117b50;--warn:#9b5d00;--a:#5b3fd0}
@media (prefers-color-scheme:dark){:root{--bg:#0f1115;--card:#171a21;--fg:#e8eaf0;--fg2:#a9afbd;--line:#2a2f3a;--ok:#3ad29f;--warn:#e0a030;--a:#9d85ff}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px 16px;background:var(--bg);color:var(--fg);font:1rem/1.55 system-ui,sans-serif}
main{width:100%;max-width:600px;background:var(--card);border:1px solid var(--line);border-radius:16px;padding:clamp(20px,5vw,36px)}
h1{margin:0;font-size:1.5rem;line-height:1.2;overflow-wrap:anywhere}
p{margin:12px 0 0;overflow-wrap:anywhere}
.state{display:flex;align-items:baseline;gap:10px;font-weight:650}
.state::before{content:'';flex:none;width:12px;height:12px;border-radius:50%;background:var(--ok)}
.state.warn::before{background:var(--warn);border-radius:2px}
.note{border-left:4px solid var(--warn);padding-left:12px}
dl{margin:20px 0 0;display:grid;grid-template-columns:max-content 1fr;gap:10px 20px;border-top:1px solid var(--line);padding-top:20px}
dt{color:var(--fg2)}dd{margin:0;overflow-wrap:anywhere}
@media (max-width:460px){dl{grid-template-columns:1fr;gap:0}dd{margin-bottom:10px}}
a{color:var(--a)}.small{color:var(--fg2);font-size:.875rem;margin-top:20px}
code{font-size:.8125rem;overflow-wrap:anywhere}
";

/// How it is, in one sentence, and whether that is good news.
fn state(core: &Core) -> (&'static str, bool) {
    let set = core.registry.public.get();
    let full = core.health().state == "full";
    if set.stopped {
        ("It is switched off for now.", false)
    } else if core.registry.public.introduces_only() {
        (
            "This month's amount is used up. It still helps devices find their server, and passes no films until next month.",
            false,
        )
    } else if full {
        ("It works, and it is full: films may be slow.", false)
    } else if set.closed {
        (
            "It works for the servers that already use it, and takes no new ones for now.",
            false,
        )
    } else {
        ("It works.", true)
    }
}

fn page(core: &Core) -> Resp {
    let set = core.registry.public.get();
    if !set.on {
        return Resp::error(404, "Nothing to see here.");
    }
    let (says, good) = state(core);
    let month = core.registry.public.so_far(core.registry.now());
    let mut rows = String::new();
    let mut row = |what: &str, value: String| {
        rows.push_str(&format!("<dt>{what}</dt><dd>{value}</dd>"));
    };
    if !set.region.is_empty() {
        row("Place", safe(&set.region));
    }
    row("Servers now", core.registry.count().to_string());
    if set.total_gb > 0 {
        let most = set.total_gb * crate::public::GB;
        let part = (month.bytes.saturating_mul(100) / most).clamp(0, 100);
        row("Used this month", format!("{part}%"));
    }
    row(
        "Each server",
        format!(
            "{} GB a month at full speed, slower after that",
            set.month_gb
        ),
    );
    row("Questions, misuse", link(&set.contact));
    if !set.rules.is_empty() {
        row("Rules", link(&set.rules));
    }
    if !set.privacy.is_empty() {
        row("Privacy", link(&set.privacy));
    }
    row("ID", format!("<code>{}</code>", core.id));
    let message = if set.message.is_empty() {
        String::new()
    } else {
        format!("<p class=\"note\">{}</p>", safe(&set.message))
    };
    let name = safe(&set.name);
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{name}</title><link rel=\"stylesheet\" href=\"/state.css\"></head><body><main>\
         <h1>{name}</h1><p class=\"state{warn}\">{says}</p>{message}\
         <p>A public WittyRelay: it helps people reach their own media server when they are away from home.</p>\
         <dl>{rows}</dl>\
         <p class=\"small\">Everything it passes on is encrypted between a person's devices and their server. The relay sees \
         the addresses they connect from and how much passes, never what.</p></main></body></html>",
        warn = if good { "" } else { " warn" },
    );
    let mut r = Resp::new(200);
    r.set("content-type", "text/html; charset=utf-8");
    r.body = body.into_bytes();
    r
}

pub fn route(core: &Core, req: &Req) -> Resp {
    let mut r = match (req.method.as_str(), req.path.as_str()) {
        ("GET" | "HEAD", "/") => page(core),
        ("GET" | "HEAD", "/state.css") => {
            let mut r = Resp::new(200);
            r.set("content-type", "text/css; charset=utf-8");
            r.body = CSS.as_bytes().to_vec();
            r
        }
        _ => Resp::error(404, "Nothing to see here."),
    };
    r.set(
        "content-security-policy",
        "default-src 'none'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    );
    r.set("x-content-type-options", "nosniff");
    r.set("referrer-policy", "no-referrer");
    r.set("cache-control", "max-age=10");
    r
}

pub fn handler(core: Arc<Core>) -> Handler {
    Arc::new(move |req| {
        let core = core.clone();
        Box::pin(async move { route(&core, &req) })
    })
}

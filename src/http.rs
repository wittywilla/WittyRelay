// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Health, readiness, metrics and the offer over plain HTTP, for Docker's
//! health check, a monitoring system, and owners setting up a server. Nothing
//! secret is served: /info is what any server is told anyway.
//!
//! * `GET /healthz`  200 while the process runs
//! * `GET /readyz`   200 once listening
//! * `GET /metrics`  Prometheus text (a bearer token if the metrics token is set)
//! * `GET /info`     the offer, with the relay's health now, and its addresses, as JSON

use std::sync::Arc;

use subtle::ConstantTimeEq;

use crate::httpd::{Handler, Req, Resp};
use crate::service::Core;

/// The routes, as a function of the request.
pub fn route(core: &Core, req: &Req) -> Resp {
    let get = req.method == "GET" || req.method == "HEAD";
    let known = ["/healthz", "/readyz", "/metrics", "/info"].contains(&req.path.as_str());
    if !known {
        return Resp::error(404, "404 page not found");
    }
    if !get {
        let mut r = Resp::error(405, "Method Not Allowed");
        r.set("allow", "GET, HEAD");
        return r;
    }
    match req.path.as_str() {
        "/healthz" => Resp::text(200, "ok\n"),
        "/readyz" => {
            if !core.ready() {
                return Resp::error(503, "not listening yet");
            }
            Resp::text(200, "ready\n")
        }
        "/metrics" => {
            let cfg = core.cfg();
            let tok = &cfg.metrics_token;
            if !tok.is_empty() {
                let got = req.header("authorization");
                let want = format!("Bearer {tok}");
                if got.as_bytes().ct_eq(want.as_bytes()).unwrap_u8() != 1 {
                    let mut r = Resp::error(401, "unauthorized");
                    r.set("www-authenticate", "Bearer");
                    return r;
                }
            }
            let mut s = String::new();
            core.m.write(&mut s);
            core.write_health(&mut s);
            let mut r = Resp::new(200);
            r.set("content-type", "text/plain; version=0.0.4; charset=utf-8");
            r.body = s.into_bytes();
            r
        }
        _ => {
            let body = serde_json::json!({"id": core.id.to_string(), "addresses": core.addrs(), "offer": core.current_offer()});
            let mut r = Resp::new(200);
            r.set("content-type", "application/json");
            r.set("cache-control", "no-store");
            r.body = format!("{body}\n").into_bytes();
            r
        }
    }
}

pub fn handler(core: Arc<Core>) -> Handler {
    Arc::new(move |req| {
        let core = core.clone();
        Box::pin(async move { route(&core, &req) })
    })
}

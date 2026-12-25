// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A small HTTP/1 server shared by the health port and the admin page: one
//! request per connection, timeouts fit for something on the internet, and a
//! plain request/response pair so handlers can be tested without a socket.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::config::split_host_port;

pub struct Req {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Lower-case names.
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub remote: String,
    /// The Host header (or the URI's authority).
    pub host: String,
}

impl Req {
    pub fn new(method: &str, uri: &str) -> Req {
        let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
        Req {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            headers: vec![],
            body: Bytes::new(),
            remote: "127.0.0.1:50000".into(),
            host: "127.0.0.1:8081".into(),
        }
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    }
    pub fn cookie(&self, name: &str) -> Option<String> {
        for (k, v) in &self.headers {
            if k == "cookie" {
                for part in v.split(';') {
                    if let Some((n, val)) = part.trim().split_once('=')
                        && n == name
                    {
                        return Some(val.to_string());
                    }
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn new(status: u16) -> Resp {
        Resp {
            status,
            headers: vec![],
            body: vec![],
        }
    }
    pub fn text(status: u16, body: &str) -> Resp {
        let mut r = Resp::new(status);
        r.set("content-type", "text/plain; charset=utf-8");
        r.body = body.as_bytes().to_vec();
        r
    }
    /// Go's http.Error: the message and a newline.
    pub fn error(status: u16, msg: &str) -> Resp {
        let mut r = Resp::text(status, &format!("{msg}\n"));
        r.set("x-content-type-options", "nosniff");
        r
    }
    pub fn redirect(status: u16, to: &str) -> Resp {
        let mut r = Resp::new(status);
        r.set("location", to);
        r
    }
    pub fn set(&mut self, k: &str, v: &str) {
        self.headers.retain(|(n, _)| n != k);
        self.headers.push((k.into(), v.into()));
    }
    pub fn add(&mut self, k: &str, v: &str) {
        self.headers.push((k.into(), v.into()));
    }
    pub fn header(&self, k: &str) -> &str {
        self.headers
            .iter()
            .find(|(n, _)| n == k)
            .map_or("", |(_, v)| v.as_str())
    }
    pub fn text_body(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub type Handler = Arc<dyn Fn(Req) -> Pin<Box<dyn Future<Output = Resp> + Send>> + Send + Sync>;

/// Turns an address as Go reads it (":8080", "127.0.0.1:8081") into candidates to bind.
pub fn bind_candidates(addr: &str) -> Vec<String> {
    match split_host_port(addr) {
        Some((h, p)) if h.is_empty() || h == "::" => {
            vec![format!("[::]:{p}"), format!("0.0.0.0:{p}")]
        }
        Some((h, p)) if h.contains(':') => vec![format!("[{h}]:{p}")],
        Some((h, p)) => vec![format!("{h}:{p}")],
        None => vec![addr.to_string()],
    }
}

pub async fn bind(addr: &str) -> std::io::Result<TcpListener> {
    let mut last = None;
    for c in bind_candidates(addr) {
        match TcpListener::bind(&c).await {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no address")))
}

/// Serves until `stop` is notified; open connections get a few seconds to finish.
pub async fn serve(listener: TcpListener, handler: Handler, max_body: usize, stop: Arc<Notify>) {
    // Nobody needs this many at once, and a stranger could hold more than the relay can carry.
    let places = Arc::new(tokio::sync::Semaphore::new(128));
    loop {
        tokio::select! {
            _ = stop.notified() => return,
            acc = listener.accept() => {
                let Ok((sock, remote)) = acc else { continue };
                let Ok(place) = places.clone().try_acquire_owned() else { continue };
                let h = handler.clone();
                tokio::spawn(async move {
                    let _place = place;
                    let io = TokioIo::new(sock);
                    let svc = service_fn(move |req: hyper::Request<Incoming>| {
                        let h = h.clone();
                        async move { Ok::<_, Infallible>(run(h, req, remote, max_body).await) }
                    });
                    let conn = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .keep_alive(false)
                        .max_buf_size(16 << 10)
                        .serve_connection(io, svc);
                    let _ = tokio::time::timeout(Duration::from_secs(20), conn).await;
                });
            }
        }
    }
}

async fn run(
    h: Handler,
    req: hyper::Request<Incoming>,
    remote: SocketAddr,
    max_body: usize,
) -> hyper::Response<Full<Bytes>> {
    let (parts, body) = req.into_parts();
    let host = parts
        .headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .or_else(|| parts.uri.authority().map(|a| a.to_string()))
        .unwrap_or_default();
    let headers = parts
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let body = match Limited::new(body, max_body).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => {
            let r = Resp::error(413, "http: request body too large");
            return into_hyper(r, false);
        }
    };
    let head = parts.method == hyper::Method::HEAD;
    let r = Req {
        method: parts.method.as_str().to_string(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or("").to_string(),
        headers,
        body,
        remote: remote.to_string(),
        host,
    };
    into_hyper(h(r).await, head)
}

fn into_hyper(r: Resp, head: bool) -> hyper::Response<Full<Bytes>> {
    let mut b = hyper::Response::builder().status(r.status);
    for (k, v) in &r.headers {
        b = b.header(k.as_str(), v.as_str());
    }
    let body = if head {
        Bytes::new()
    } else {
        Bytes::from(r.body)
    };
    b.body(Full::new(body))
        .unwrap_or_else(|_| hyper::Response::new(Full::new(Bytes::new())))
}

/// `application/x-www-form-urlencoded`, as a list.
pub fn parse_form(b: &[u8]) -> Vec<(String, String)> {
    let s = String::from_utf8_lossy(b);
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|x| u8::from_str_radix(x, 16).ok());
                if let Some(v) = h {
                    out.push(v);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for c in s.bytes() {
        if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) {
            o.push(c as char);
        } else if c == b' ' {
            o.push('+');
        } else {
            o.push_str(&format!("%{c:02X}"));
        }
    }
    o
}

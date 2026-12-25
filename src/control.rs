// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! How the command line speaks to the relay that runs: over this computer's own loopback address, with a secret made
//! at each start and kept in `control.json` in the data folder, which only the relay's user and the administrator
//! can read.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use crate::codes::SERVERS;
use crate::httpd::{Handler, Req, Resp, serve};
use crate::service::Core;

const FILE: &str = "control.json";
const MOST: usize = 16 << 10;

#[derive(Serialize, Deserialize)]
struct Door {
    port: u16,
    secret: String,
}

/// Opens the door and answers until `stop`.
pub async fn run(core: Arc<Core>, stop: Arc<Notify>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let door = Door {
        port: listener.local_addr()?.port(),
        secret: crate::util::random_token(24),
    };
    let path = Path::new(&core.cfg().data_dir).join(FILE);
    crate::settings::write_atomic(&path, serde_json::to_string(&door)?.as_bytes())
        .map_err(std::io::Error::other)?;
    let secret = door.secret;
    let handler: Handler = Arc::new(move |req| {
        let (core, secret) = (core.clone(), secret.clone());
        Box::pin(async move {
            let shown = req
                .header("x-wittyrelay")
                .as_bytes()
                .ct_eq(secret.as_bytes());
            if !bool::from(shown) || !req.header("origin").is_empty() {
                return Resp::error(403, "forbidden");
            }
            // Right after the start its address isn't known yet, and a code holds that.
            core.has_looked().await;
            let mut r = Resp::new(200);
            r.set("content-type", "application/json");
            r.body = answer(&core, &req).to_string().into_bytes();
            r
        })
    });
    serve(listener, handler, MOST, stop).await;
    let _ = std::fs::remove_file(path);
    Ok(())
}

fn answer(core: &Core, req: &Req) -> Value {
    let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
    let text = |k: &str| body[k].as_str().unwrap_or_default().to_owned();
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/code") => {
            let made = if body["new"] == true || core.registry.codes.list().is_empty() {
                let most = body["servers"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(SERVERS);
                core.registry
                    .codes
                    .make(&text("name"), most)
                    .map(|(id, _)| Some(id))
            } else {
                Ok(Some(text("id")).filter(|id| !id.is_empty()))
            };
            match made.and_then(|id| core.code(id.as_deref())) {
                Ok((id, code)) => json!({"id": id, "code": code}),
                Err(e) => json!({"error": e}),
            }
        }
        ("GET", "/codes") => json!({"codes": core.registry.codes.list()}),
        ("POST", "/take-back") => match core.registry.take_back(&text("id")) {
            Ok(true) => json!({}),
            Ok(false) => json!({"error": "There is no code with that name. See: wittyrelay codes"}),
            Err(e) => json!({"error": e}),
        },
        ("GET", "/public") => serde_json::to_value(core.public_now()).unwrap_or_default(),
        ("POST", "/public") => {
            // What isn't said stays as it is.
            let mut all = serde_json::to_value(&*core.registry.public.get()).unwrap_or_default();
            if let (Some(all), Some(new)) = (all.as_object_mut(), body.as_object()) {
                all.extend(new.clone());
            }
            let set = serde_json::from_value(all).map_err(|e| e.to_string());
            match set.and_then(|set| core.set_public(set)) {
                Ok(()) => json!({}),
                Err(e) => json!({"error": e}),
            }
        }
        ("POST", "/admin-password") => {
            let new = text("password");
            let wrong = crate::admin::auth::check_new_password(&new, &new);
            let set = if wrong.is_empty() {
                crate::admin::auth::set_password(&core.cfg().data_dir, &new)
            } else {
                Err(wrong)
            };
            match set {
                Ok(()) => json!({}),
                Err(e) => json!({"error": e}),
            }
        }
        ("POST", "/block") => {
            let done = if body["again"] == true {
                core.unblock_named(&text("who"))
            } else {
                core.block_named(&text("who"))
            };
            match done {
                Ok(()) => json!({}),
                Err(e) => json!({"error": e}),
            }
        }
        ("GET", "/status") => {
            let now = core.snapshot();
            json!({
                "ready": now.ready, "port": now.port, "servers": now.servers, "circuits": now.circuits,
                "places": core.places().iter().map(ToString::to_string).collect::<Vec<_>>(),
            })
        }
        _ => {
            json!({"error": "The relay that runs is another version than this program. Restart it."})
        }
    }
}

/// Asks the relay that runs on this computer.
pub async fn ask(dir: &str, method: &str, path: &str, body: &Value) -> Result<Value, String> {
    let file = Path::new(dir).join(FILE);
    let door: Door = match std::fs::read(&file) {
        Ok(b) => serde_json::from_slice(&b)
            .map_err(|_| "The relay is just starting. Try again.".to_owned())?,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err("Only the administrator may do this. Put sudo before the command.".into());
        }
        Err(_) => return Err("The relay isn't running on this computer.".into()),
    };
    let talk = async {
        let mut s = TcpStream::connect(("127.0.0.1", door.port)).await?;
        let body = body.to_string();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-WittyRelay: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            door.secret,
            body.len()
        );
        s.write_all(head.as_bytes()).await?;
        s.write_all(body.as_bytes()).await?;
        let mut out = String::new();
        s.take(1 << 20).read_to_string(&mut out).await?;
        Ok::<_, std::io::Error>(out)
    };
    let said = tokio::time::timeout(Duration::from_secs(10), talk)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("The relay isn't running on this computer.")?;
    let value: Value = said
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .ok_or("The relay didn't answer as it should. Restart it.")?;
    match value["error"].as_str() {
        Some(e) => Err(e.to_owned()),
        None => Ok(value),
    }
}

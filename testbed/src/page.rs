// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Somebody far away opens the real Connect page in a real browser and comes in with an invitation, first its file
//! and then its link. The server asks first: it says "wait" a few times before its yes. `web/connect.mjs` presses the
//! buttons; the testbed plays the server's list. Only with `page=` and `node=`, as docs/BROWSER.md tells.

use std::{path::Path, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    Outcome, Program, Tools,
    television::{PASSWORD, SECRET, Setup},
};

/// How often the server says that somebody still has to say yes.
const WAITS: u32 = 3;
const NUMBER: &str = "482913";

/// An invitation's link, as the server makes it: its addresses, and the marks a browser needs.
fn link(server: &str, addrs: &[String], web: &[String]) -> String {
    let marks = web.iter().filter_map(|w| {
        let (_, rest) = w.split_once("/certhash/")?;
        let (hash, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let relay = rest
            .strip_prefix("p2p/")
            .and_then(|r| r.split_once("/p2p-circuit"));
        Some(relay.map_or(hash.to_owned(), |(id, _)| {
            format!("{}.{hash}", &id[id.len().saturating_sub(8)..])
        }))
    });
    let mut marks: Vec<String> = marks.collect();
    marks.sort();
    marks.dedup();
    let parts = addrs.iter().map(|a| format!("&a={a}"));
    let parts = parts.chain(marks.iter().map(|m| format!("&w={m}")));
    format!(
        "wittymedia://p2p/{server}?s={SECRET}&n=Testbed{}",
        parts.collect::<String>()
    )
}

impl Setup<'_> {
    pub async fn page(
        &self,
        away: usize,
        browser: &str,
        server: &mut Program,
        mut settings: Value,
        addrs: Vec<String>,
        web: Vec<String>,
    ) -> std::io::Result<Outcome> {
        let mut done = Outcome::default();
        let all = addrs.iter().take(4).chain(&web).take(12).cloned().collect();
        let file = match self.file(all) {
            Ok(file) => file,
            Err(words) => {
                done.words = words;
                return Ok(done);
            }
        };
        let told = json!({"file": STANDARD.encode(file), "password": PASSWORD, "number": NUMBER,
            "link": link(self.server_id, &addrs, &web)});
        let env = [
            ("PAGE", self.tools.page.display().to_string()),
            ("BROWSER", browser.to_owned()),
            ("OUT", self.dir.display().to_string()),
            ("TOLD", told.to_string()),
        ];
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("web/connect.mjs");
        let script = script.display().to_string();
        let mut page = Program::start(
            self.world,
            away,
            &self.tools.node,
            &[&script],
            &env,
            &self.dir.join("page.log"),
        )?;
        let answers = async {
            let (mut heard, mut shown) = (0, 0);
            loop {
                let asks = server.said.borrow().get(heard).map(|(_, v)| v.clone());
                let Some(asks) = asks else {
                    if server.said.changed().await.is_err() {
                        return;
                    }
                    continue;
                };
                heard += 1;
                if asks["type"] != "enrol" || asks["secret"] != SECRET {
                    continue;
                }
                shown += 1;
                let mut answer = json!({"type": "enrol", "ref": asks["ref"], "ok": false, "reason": "waiting",
                    "error": "waiting", "number": NUMBER, "serverName": "Testbed"});
                if shown > WAITS {
                    shown = 0;
                    // Shown by the invitation's own key, for the device's.
                    let device = [&asks["device"], &asks["id"]]
                        .into_iter()
                        .find(|d| d.as_str().is_some_and(|d| !d.is_empty()));
                    if let (Some(list), Some(device)) = (settings["devices"].as_array_mut(), device)
                    {
                        list.push(device.clone());
                    }
                    server.say(&settings).await;
                    answer = json!({"type": "enrol", "ref": asks["ref"], "ok": true, "code": "TESTBED", "serverName": "Testbed"});
                }
                server.say(&answer).await;
            }
        };
        let end = page.hears(Duration::from_secs(170), |v| v["type"] == "end");
        let end = tokio::select! { end = end => end, () = answers => None };
        let _ = timeout(Duration::from_secs(5), page.child.wait()).await;
        let Some((_, end)) = end else {
            done.words = "the browser said nothing".into();
            return Ok(done);
        };
        done.connected = end["connected"].as_f64();
        done.picture = end["picture"].as_f64();
        done.mbit = end["mbit"].as_f64().unwrap_or(0.0);
        done.path = end["path"].as_str().unwrap_or_default().to_owned();
        done.words = end["words"].as_str().unwrap_or_default().to_owned();
        Ok(done)
    }
}

/// Whether the browser rows can be tried.
pub fn there(tools: &Tools) -> bool {
    tools.page.join("index.html").is_file() && tools.node.is_file()
}

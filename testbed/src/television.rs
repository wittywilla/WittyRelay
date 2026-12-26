// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A phone hands a television beside it an invitation's `.wittyrelay` file, far from the server, and the television
//! gets in with it. The programs and the file are the real ones; the testbed plays both apps and the server's list.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::sleep;
use wittyrelay_code::RelayCode;
use wittyrelay_file::{Contents, Invitation, Kind, Opened, Server};

use crate::{Outcome, Program, Tools, get, key, world::World};

pub const SECRET: &str = "testbed-invitation-0123456789";
pub const PASSWORD: &str = "a password for the testbed";

/// The ID that the server's relay lets in for as long as the invitation is open.
pub fn enrol_id() -> String {
    let seed = Sha256::digest(format!("wittymedia relay enrol v1\n{SECRET}"));
    let key = SigningKey::from_bytes(&seed.into());
    let code = RelayCode {
        relay: key.verifying_key().to_bytes(),
        key: [0; 16],
        port: 0,
        places: Vec::new(),
    };
    code.id()
}

pub struct Setup<'a> {
    pub tools: &'a Tools,
    pub world: &'a World,
    pub dir: &'a Path,
    /// The router that the television and the phone are behind.
    pub gate: Option<usize>,
    pub server_key: &'a str,
    pub server_id: &'a str,
    pub locked: bool,
}

type Said<T> = Result<T, String>;

async fn next(program: &Program, kind: &str, secs: u64) -> Said<Value> {
    let heard = program
        .hears(Duration::from_secs(secs), |v| {
            v["type"] == kind || v["type"] == "error"
        })
        .await;
    match heard {
        Some((_, v)) if v["type"] == kind => Ok(v),
        Some((_, v)) => Err(format!("{kind}: {}", v["message"])),
        None => Err(format!("no {kind}")),
    }
}

impl Setup<'_> {
    pub fn file(&self, addrs: Vec<String>) -> Said<Vec<u8>> {
        let seed = STANDARD
            .decode(self.server_key)
            .map_err(|e| e.to_string())?;
        let seed = seed.try_into().map_err(|_| "the server's key is no seed")?;
        let signs = SigningKey::from_bytes(&seed);
        let contents = Contents {
            kind: Kind::Invite,
            server: Server {
                id: self.server_id.into(),
                name: "Testbed".into(),
                ..Server::default()
            },
            addrs,
            invite: Some(Invitation {
                secret: SECRET.into(),
                until: 4_000_000_000,
                uses: 1,
                asks: false,
                profile: "Testbed".into(),
                administrator: false,
            }),
            relay: None,
            from: "Testbed".into(),
            made: 1_700_000_000,
            protected: false,
            must: Vec::new(),
        };
        let password = self.locked.then_some(PASSWORD);
        contents
            .write(password, |bytes| signs.sign(bytes).to_bytes())
            .map_err(|e| e.to_string())
    }

    /// What the television's app does with what it was handed.
    fn read(offered: &Value) -> Said<Contents> {
        let text = offered["file"].as_str().unwrap_or_default();
        let bytes = STANDARD.decode(text).map_err(|e| e.to_string())?;
        match wittyrelay_file::open(&bytes).map_err(|e| e.to_string())? {
            Opened::Open(contents) => Ok(*contents),
            Opened::Locked(locked) => {
                let password = offered["password"].as_str().ok_or("no password came")?;
                locked.unlock(password).map_err(|e| e.to_string())
            }
        }
    }

    pub async fn run(
        &self,
        tv: usize,
        server: &mut Program,
        settings: Value,
        addrs: Vec<String>,
        relays: &[String],
    ) -> std::io::Result<Outcome> {
        // An invitation's file also says how to come through the server's relays.
        let through = relays
            .iter()
            .map(|r| format!("{r}/p2p-circuit/p2p/{}", self.server_id));
        let addrs = addrs.into_iter().chain(through).take(12).collect();
        let phone = self.world.host()?;
        self.world
            .joins(phone, Some([192, 168, 21, 30].into()), None, self.gate)?;
        let mut done = Outcome::default();
        if let Err(words) = self
            .go(tv, phone, server, settings, addrs, &mut done)
            .await?
        {
            done.words = words;
        }
        Ok(done)
    }

    async fn go(
        &self,
        tv: usize,
        phone: usize,
        server: &mut Program,
        settings: Value,
        addrs: Vec<String>,
        done: &mut Outcome,
    ) -> std::io::Result<Said<()>> {
        let (tv_key, tv_id) = key(self.tools)?;
        let start = |host, mode: &'static [&'static str], log: &str| {
            let log = self.dir.join(log);
            Program::start(self.world, host, &self.tools.connect, mode, &[], &log)
        };
        let mut shows = start(tv, &["join"], "tv.log")?;
        let mut gives = start(phone, &["give"], "phone.log")?;
        let mut client = start(tv, &[], "device.log")?;
        let steps = async {
            let file = self.file(addrs)?;
            shows
                .say(&json!({"key": tv_key, "name": "TV", "platform": "android"}))
                .await;
            let code = next(&shows, "code", 20).await?;
            gives.say(&json!({"code": code["code"]})).await;
            let seen = next(&gives, "compare", 30).await?;
            let shown = next(&shows, "compare", 10).await?;
            if (&seen["picture"], &seen["digits"]) != (&shown["picture"], &shown["digits"]) {
                return Err("the two screens show something else".to_owned());
            }
            let mut gift = json!({"type": "give", "file": STANDARD.encode(file)});
            if self.locked {
                gift["password"] = json!(PASSWORD);
            }
            gives.say(&gift).await;
            let held = Self::read(&next(&shows, "offered", 10).await?)?;
            shows.say(&json!({"type": "answer", "ok": true})).await;
            next(&gives, "done", 10).await?;
            next(&shows, "taken", 10).await?;

            let yes = Instant::now();
            let secret = held.invite.map(|i| i.secret).unwrap_or_default();
            client
                .say(&json!({"key": tv_key, "server": held.server.id, "addrs": held.addrs, "relays": [],
                    "layers": settings["layers"], "port": 0}))
                .await;
            let ready = next(&client, "ready", 10).await?;
            client
                .say(&json!({"type": "enrol", "secret": secret, "name": "TV", "platform": "android"}))
                .await;
            let asks = next(server, "enrol", 30).await?;
            if asks["secret"] != SECRET {
                return Err("the server was shown something else".into());
            }
            let mut settings = settings;
            settings["devices"] = json!([tv_id]);
            settings["enrolIds"] = json!([]);
            server.say(&settings).await;
            server
                .say(&json!({"type": "enrol", "ref": asks["ref"], "ok": true, "code": "TESTBED", "serverName": "Testbed"}))
                .await;
            let answer = next(&client, "enrol", 20).await?;
            if answer["ok"] != true || answer["code"] != "TESTBED" {
                return Err(format!("not let in: {}", answer["error"]));
            }
            done.connected = Some(yes.elapsed().as_secs_f64());
            let port = ready["port"].as_u64().unwrap_or(0) as u16;
            let pass = ready["secret"].as_str().unwrap_or_default();
            let at = self.world.space(tv);
            while yes.elapsed() < Duration::from_secs(30) {
                let wait = Duration::from_secs(10);
                if let Ok(took) = get(&at, port, pass, 2_000_000, wait).await {
                    done.picture = Some(yes.elapsed().as_secs_f64());
                    done.mbit = 16.0 / took.as_secs_f64();
                    done.path = client.path();
                    return Ok(());
                }
                sleep(Duration::from_millis(200)).await;
            }
            Err("let in, but nothing came through".into())
        };
        Ok(steps.await)
    }
}

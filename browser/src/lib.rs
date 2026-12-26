// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The way from a web page to a server at home. The page has a file, a code or a link that says where the server is and
//! who it is; from there on nobody else is needed, and nobody in between can read or change anything.

mod channel;
mod http;
mod meet;
mod node;
mod webrtc;
mod words;

use std::cell::RefCell;
use std::rc::Rc;

use libp2p::{PeerId, identity::Keypair};
use wasm_bindgen::prelude::*;
use wittyrelay_file::{Bad, Contents, Opened};
use wittyrelay_flow::Flow;

use words::{Enrol, Enrolled, PROTO_ENROL, PROTO_WHERE, Where, talk};

/// The server's own HTTP, with the reader setting the pace.
const PROTO_WEB: &str = "/wittymedia/web/1.0.0";

fn wrong(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

/// The browser's own node.
#[wasm_bindgen]
pub struct Way {
    node: node::Node,
    me: PeerId,
}

fn peer(text: &str) -> Result<PeerId, JsError> {
    text.parse().map_err(wrong)
}

#[wasm_bindgen]
impl Way {
    /// `seed` is the device's key, 32 bytes. Without one it is a new device every time.
    #[wasm_bindgen(constructor)]
    pub fn new(seed: Option<Vec<u8>>) -> Result<Way, JsError> {
        let key = match seed {
            Some(s) => Keypair::ed25519_from_bytes(s).map_err(wrong)?,
            None => Keypair::generate_ed25519(),
        };
        let me = key.public().to_peer_id();
        Ok(Way {
            node: node::Node::start(key).map_err(wrong)?,
            me,
        })
    }

    /// This browser's ID, as the server lists it.
    #[wasm_bindgen(getter)]
    pub fn id(&self) -> String {
        self.me.to_string()
    }

    /// Connects by any of these addresses. Says how: `direct`, `relayed`, or `introduced` when the relay passes nothing
    /// on and [`Way::meet`] has to find a straight way first.
    pub async fn connect(&self, server: &str, addrs: Vec<String>) -> Result<String, JsError> {
        let server = peer(server)?;
        let node = self.node.clone();
        meet::connect(&node, server, meet::usable(server, &addrs))
            .await
            .map(Into::into)
            .map_err(wrong)
    }

    /// Looks for a straight way while a relay is in use, and changes to it.
    pub async fn meet(&self, server: &str, addrs: Vec<String>) -> Result<(), JsError> {
        let server = peer(server)?;
        let node = self.node.clone();
        meet::meet(&node, server, &meet::usable(server, &addrs))
            .await
            .map_err(wrong)
    }

    /// Where the server can be found from now on.
    pub async fn whereabouts(&self, server: &str) -> Result<Vec<String>, JsError> {
        let mut stream = self
            .node
            .open(peer(server)?, PROTO_WHERE)
            .await
            .map_err(wrong)?;
        let at: Where = talk(&mut stream, None::<&()>).await.map_err(wrong)?;
        Ok(at
            .addrs
            .into_iter()
            .filter(|a| a.contains("/webrtc-direct/"))
            .collect())
    }

    /// Ends every connection to the server.
    pub fn leave(&self, server: &str) -> Result<(), JsError> {
        self.node.close(peer(server)?, false);
        Ok(())
    }

    /// How the server is reached now: `direct`, `relayed`, or nothing.
    pub fn way(&self, server: &str) -> Result<Option<String>, JsError> {
        Ok(self.node.way(&peer(server)?).map(Into::into))
    }

    /// Asks the server something. `headers` are names and values in turn.
    pub async fn ask(
        &self,
        server: &str,
        method: &str,
        path: &str,
        headers: Vec<String>,
        body: Option<Vec<u8>>,
    ) -> Result<Answer, JsError> {
        if self.node.way(&peer(server)?) == Some("introduced") {
            return Err(JsError::new("there is no straight way to the server yet"));
        }
        let stream = self
            .node
            .open(peer(server)?, PROTO_WEB)
            .await
            .map_err(wrong)?;
        let asking = node::Asking::new(&self.node);
        let headers: Vec<(String, String)> = headers
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0].clone(), p[1].clone()))
            .collect();
        let answer = http::ask(Flow::new(stream), method, path, &headers, body)
            .await
            .map_err(wrong)?;
        let headers = answer
            .headers
            .iter()
            .flat_map(|(n, v)| [n.clone(), v.clone()])
            .collect();
        Ok(Answer {
            status: answer.status,
            headers,
            inner: Rc::new(RefCell::new(Some((answer, asking)))),
        })
    }
}

/// An answer that is still being read, and what counts it as under way.
type Open = (http::Answer<Flow<libp2p_stream::Stream>>, node::Asking);

/// What the server answered.
#[wasm_bindgen]
pub struct Answer {
    #[wasm_bindgen(readonly)]
    pub status: u16,
    headers: Vec<String>,
    inner: Rc<RefCell<Option<Open>>>,
}

#[wasm_bindgen]
impl Answer {
    /// Names and values in turn.
    #[wasm_bindgen(getter)]
    pub fn headers(&self) -> Vec<String> {
        self.headers.clone()
    }

    /// Nobody wants the rest: the server learns it, and stops sending.
    pub async fn stop(&self) {
        let answer = self.inner.borrow_mut().take();
        if let Some((answer, _)) = answer {
            answer.stop().await;
        }
    }

    /// The next piece of the body, or nothing at its end. One at a time.
    pub async fn next(&self) -> Result<Option<Vec<u8>>, JsError> {
        let Some((mut answer, asking)) = self.inner.borrow_mut().take() else {
            return Ok(None);
        };
        let piece = answer.next().await.map_err(wrong)?;
        if piece.is_some() {
            *self.inner.borrow_mut() = Some((answer, asking));
        }
        Ok(piece)
    }
}

fn json(value: &impl serde::Serialize) -> Result<String, JsError> {
    serde_json::to_string(value).map_err(wrong)
}

/// Reads a `.wittyrelay` file. The answer is JSON: `{"contents": …}`, or `{"locked": true}` when it needs its password,
/// or `{"bad": …}` with why not. A password takes 64 MiB and a second or more, so a worker does it.
#[wasm_bindgen]
pub fn read_file(bytes: &[u8], password: Option<String>) -> Result<String, JsError> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "lowercase")]
    enum Read {
        Contents(Box<Contents>),
        Locked(bool),
        Bad(String),
    }
    let read = match (wittyrelay_file::open(bytes), password) {
        (Ok(Opened::Open(contents)), _) => Ok(Read::Contents(contents)),
        (Ok(Opened::Locked(_)), None) => Ok(Read::Locked(true)),
        (Ok(Opened::Locked(locked)), Some(p)) => {
            locked.unlock(&p).map(|c| Read::Contents(Box::new(c)))
        }
        (Err(e), _) => Err(e),
    };
    json(&read.unwrap_or_else(|e: Bad| Read::Bad(format!("{e:?}"))))
}

/// Reads an invitation link, as text or from a QR code: `wittymedia://p2p/…`, or any address with `#p2p/…` at its end,
/// whose host never gets to see that part. The answer is the same JSON as [`read_file`]'s: `contents` with `server`,
/// `addrs` and `invite`, or `bad`.
#[wasm_bindgen]
pub fn read_link(text: &str) -> Result<String, JsError> {
    json(&match wittyrelay_code::link::read(text) {
        Ok(link) => serde_json::json!({ "contents": {
            "server": { "id": link.server, "name": link.name },
            "addrs": link.addrs,
            "invite": { "secret": link.secret },
        }}),
        Err(why) => serde_json::json!({ "bad": why }),
    })
}

/// Shows an invitation, which puts the key `seed` on the server's list. The answer is JSON; when its `reason` is
/// `waiting`, somebody was asked, and it is shown again a little later.
#[wasm_bindgen]
pub async fn enrol(
    server: String,
    addrs: Vec<String>,
    secret: String,
    name: String,
    seed: Vec<u8>,
) -> Result<String, JsError> {
    let seed: [u8; 32] = seed.try_into().map_err(|_| JsError::new("not a key"))?;
    let device = Keypair::ed25519_from_bytes(seed)
        .map_err(wrong)?
        .public()
        .to_peer_id()
        .to_string();
    let key = Keypair::ed25519_from_bytes(words::invitation_key(&secret)).map_err(wrong)?;
    let shown_by = key.public().to_peer_id().to_string();
    let to = peer(&server)?;
    let node = node::Node::start(key).map_err(wrong)?;
    meet::connect(&node, to, meet::usable(to, &addrs))
        .await
        .map_err(wrong)?;
    let mut stream = node.open(to, PROTO_ENROL).await.map_err(wrong)?;
    let show = Enrol::new(&secret, &name, &server, &shown_by, &device, &seed);
    let answer: Enrolled = talk(&mut stream, Some(&show)).await.map_err(wrong)?;
    node.close(to, false);
    json(&answer)
}

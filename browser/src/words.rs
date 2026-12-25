// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What a browser and a server say to each other besides HTTP: one message each, JSON after its length in four bytes.

use std::io;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer as _, SigningKey};
use futures::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest as _, Sha256};

pub const PROTO_MEET: &str = "/wittymedia/meet/1.0.0";
pub const PROTO_WHERE: &str = "/wittymedia/where/1.0.0";
pub const PROTO_ENROL: &str = "/wittymedia/enrol/1.0.0";
const MOST: usize = 4 << 10;

#[derive(Serialize)]
pub struct Meet {
    pub v: u32,
    pub seen: Vec<String>,
}

#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct Where {
    pub addrs: Vec<String>,
}

/// An invitation, shown from its own key on behalf of the device's.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Enrol {
    v: u32,
    secret: String,
    name: String,
    platform: &'static str,
    device: String,
    device_sig: String,
}

/// The server's answer, passed on to the page as it is.
#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Enrolled {
    pub ok: bool,
    /// `waiting`, `wrong`, `expired`, `used`, `refused`, `too-many-tries` or `off`.
    pub reason: String,
    pub error: String,
    /// While an administrator is asked: what they are to see.
    pub number: String,
    /// Signs the device in once.
    pub code: String,
    pub server_name: String,
}

/// The key an invitation has of its own.
pub fn invitation_key(secret: &str) -> [u8; 32] {
    Sha256::digest(format!("wittymedia relay enrol v1\n{secret}")).into()
}

impl Enrol {
    /// `shown_by` is the ID of the invitation's key, `device` and `seed` the browser's own.
    pub fn new(
        secret: &str,
        name: &str,
        server: &str,
        shown_by: &str,
        device: &str,
        seed: &[u8; 32],
    ) -> Enrol {
        let bound = format!("wittymedia enrol for v1\n{server}\n{shown_by}");
        Enrol {
            v: 1,
            secret: secret.to_owned(),
            name: name.to_owned(),
            platform: "browser",
            device: device.to_owned(),
            device_sig: STANDARD.encode(
                SigningKey::from_bytes(seed)
                    .sign(bound.as_bytes())
                    .to_bytes(),
            ),
        }
    }
}

/// Says one thing and reads the answer.
pub async fn talk<S, Q, A>(stream: &mut S, question: Option<&Q>) -> io::Result<A>
where
    S: AsyncRead + AsyncWrite + Unpin,
    Q: Serialize,
    A: DeserializeOwned,
{
    if let Some(question) = question {
        let body = serde_json::to_vec(question).map_err(io::Error::other)?;
        let length = u32::try_from(body.len()).map_err(io::Error::other)?;
        stream
            .write_all(&[&length.to_be_bytes()[..], &body].concat())
            .await?;
        stream.flush().await?;
    }
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MOST {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not an answer"));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

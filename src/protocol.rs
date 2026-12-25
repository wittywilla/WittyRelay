// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The wire format, shared with WittyMediaServer. Each message is a 4-byte
//! big-endian length and that many bytes of JSON; one request and one answer
//! per stream.

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize};

pub const PROTO_RELAY: &str = "/wittymedia/relay/1.0.0";
pub const PROTO_INFO: &str = "/wittymedia/relay-info/1.0.0";
pub const PROTO_REGISTER: &str = "/wittyrelay/register/1.0.0";

/// A registration listing 1024 devices is about 54 kB.
pub const MAX_REGISTER: usize = 64 << 10;
pub const MAX_ANSWER: usize = 4 << 10;

/// How the relay is doing, told to servers with its offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// ok, busy, full or starting.
    pub state: String,
    /// The fullest of servers, device connections, all connections and bandwidth, rounded to 10.
    pub load: i64,
}

/// What the relay allows, told to servers before they use it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub v: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub software: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub access: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kbps: i64,
    #[serde(default, rename = "totalKbps", skip_serializing_if = "is_zero")]
    pub total_kbps: i64,
    #[serde(default, rename = "maxHeight", skip_serializing_if = "is_zero")]
    pub max_height: i64,
    #[serde(default, rename = "dataMiB", skip_serializing_if = "is_zero")]
    pub data_mib: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub minutes: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub servers: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub circuits: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<Health>,
    /// For browsers: the hash of the relay's certificate. They come in at its UDP port.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web: String,
    /// Said by a relay for everybody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<About>,
}

/// What a relay for everybody says of itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct About {
    pub region: String,
    /// An e-mail address or page, also to report misuse.
    pub contact: String,
    pub rules: String,
    pub privacy: String,
    /// What whoever runs it wants everybody to know.
    pub message: String,
    /// It takes no servers it doesn't know.
    pub closed: bool,
    /// What a server may pass on in a month at full speed.
    pub month_gb: i64,
    /// Its month is used up: it introduces devices to servers and passes nothing on.
    pub introductions: bool,
}

/// How a server stands with a relay for everybody.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Standing {
    /// Passed on this month, and how much of it goes at full speed.
    pub used_mb: i64,
    pub most_mb: i64,
    /// How fast it goes now that its month is used up. 0: at full speed.
    pub slow_kbps: i64,
    pub introductions: bool,
    /// When a new month begins, in Unix seconds.
    pub until: i64,
    pub message: String,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// What a server sends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RegisterRequest {
    #[serde(default)]
    pub v: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub devices: Vec<String>,
    /// The keys of its open invitations: they get through only to show one, on tighter limits than a device.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_as_empty"
    )]
    pub invites: Vec<String>,
    /// The answer to the puzzle a relay for everybody set.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proof: String,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(d)?.unwrap_or_default())
}

/// The answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub ok: bool,
    /// key | full | busy | bad | blocked | puzzle | closed | stopped
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, rename = "ttlSec", skip_serializing_if = "is_zero")]
    pub ttl_sec: i64,
    pub offer: Offer,
    /// With busy: seconds until this relay takes a registration from that server again.
    #[serde(default, rename = "retryAfterSec", skip_serializing_if = "is_zero")]
    pub retry_after_sec: i64,
    /// With puzzle: what to solve before asking again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub puzzle: Option<crate::puzzle::Puzzle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
}

#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error("message too long")]
    TooLong,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not a message: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes one message, refusing one longer than `limit`.
pub async fn write_message<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    v: &T,
    limit: usize,
) -> Result<(), MessageError> {
    let b = serde_json::to_vec(v)?;
    if b.len() > limit {
        return Err(MessageError::TooLong);
    }
    let mut buf = Vec::with_capacity(4 + b.len());
    buf.extend_from_slice(&(b.len() as u32).to_be_bytes());
    buf.extend_from_slice(&b);
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

/// Reads one message, refusing one longer than `limit` before reading any of it.
pub async fn read_message<R: AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
    r: &mut R,
    limit: usize,
) -> Result<T, MessageError> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head).await?;
    let n = u32::from_be_bytes(head) as u64;
    if n == 0 || n > limit as u64 {
        return Err(MessageError::TooLong);
    }
    let mut b = vec![0u8; n as usize];
    r.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}

/// `read_message` over bytes already in memory.
pub fn read_message_bytes<T: serde::de::DeserializeOwned>(
    b: &[u8],
    limit: usize,
) -> Result<T, MessageError> {
    futures::executor::block_on(read_message(&mut futures::io::Cursor::new(b), limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FuzzReadMessage: arbitrary bytes never panic, and a result obeys the limit.
    #[test]
    fn fuzz_read_message_never_panics() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(1000), |(b in proptest::collection::vec(any::<u8>(), 0..300), limit in 1usize..200)| {
            if let Ok(v) = read_message_bytes::<serde_json::Value>(&b, limit) {
                prop_assert!(serde_json::to_vec(&v).is_ok());
                prop_assert!(b.len() >= 4);
                prop_assert!(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize <= limit);
            }
        });
    }

    #[test]
    fn a_message_over_the_limit_is_refused_before_reading() {
        let mut b = (1000u32).to_be_bytes().to_vec();
        b.extend_from_slice(b"{}");
        assert!(matches!(
            read_message_bytes::<serde_json::Value>(&b, 10),
            Err(MessageError::TooLong)
        ));
    }
}

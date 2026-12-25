// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay code: one text (or QR) with all a server needs to use a relay. Whoever has it may put a server on the
//! relay until it is taken back, so it is as good as a key; it lets nobody read or manage anything.
//!
//! `wittyrelay:` and base58 of: the version (1), the relay's Ed25519 key (32 bytes), the access key (16), the port
//! (2, big-endian), how many places follow (1), each place (4 and an IPv4 address, 6 and an IPv6 address, or 1, a
//! length and a name), and the first 4 bytes of the SHA-256 of all of that, so that a slip is seen at once.

pub mod link;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use sha2::{Digest, Sha256};

pub const PREFIX: &str = "wittyrelay:";
const VERSION: u8 = 1;
/// No code is longer; anything that is isn't read.
const MOST: usize = 600;
const MOST_PLACES: usize = 6;
/// What a libp2p ID made from an Ed25519 key starts with: the key follows, whole.
const ID_START: [u8; 6] = [0x00, 0x24, 0x08, 0x01, 0x12, 0x20];

/// Where a relay can be found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Ip(IpAddr),
    Name(String),
}

impl Place {
    /// An address or a name, as a person writes it. `None` when it is neither.
    pub fn read(text: &str) -> Option<Place> {
        let text = text.trim().trim_matches(['[', ']']);
        if let Ok(ip) = text.parse() {
            return Some(Place::Ip(ip));
        }
        let label = |l: &str| {
            (1..=63).contains(&l.len())
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        };
        let good = text.len() <= 200 && text.contains('.') && text.split('.').all(label);
        good.then(|| Place::Name(text.to_ascii_lowercase()))
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::Ip(ip) => ip.fmt(f),
            Place::Name(name) => name.fmt(f),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RelayCode {
    /// The relay's own Ed25519 key: who it is.
    pub relay: [u8; 32],
    /// What lets a server in. Secret.
    pub key: [u8; 16],
    pub port: u16,
    pub places: Vec<Place>,
}

/// Without the key.
impl std::fmt::Debug for RelayCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayCode")
            .field("id", &self.id())
            .field("port", &self.port)
            .field("places", &self.places)
            .finish_non_exhaustive()
    }
}

/// Why a text isn't a relay code, in words for the person who pasted it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Bad {
    #[error("That isn't a relay code. It starts with \u{201c}wittyrelay:\u{201d}.")]
    NotOne,
    #[error("Part of the code is missing or changed. Copy all of it, or scan the QR code.")]
    Damaged,
    #[error("This code is from a newer WittyRelay. Update WittyMediaServer first.")]
    Newer,
}

/// The Ed25519 key in a libp2p ID (12D3KooW…), when that is what it was made from.
pub fn relay_of(id: &str) -> Option<[u8; 32]> {
    let raw = bs58::decode(id).into_vec().ok()?;
    raw.strip_prefix(&ID_START)?.try_into().ok()
}

/// Whether a text is meant as a relay code, a good one or not.
pub fn looks_like(text: &str) -> bool {
    text.trim_start()
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

impl RelayCode {
    /// The relay's libp2p ID, as text.
    pub fn id(&self) -> String {
        bs58::encode([&ID_START[..], &self.relay].concat()).into_string()
    }

    /// The key as a server shows it to the relay.
    pub fn access(&self) -> String {
        key_text(&self.key)
    }

    /// The code as text.
    pub fn text(&self) -> String {
        let mut b = vec![VERSION];
        b.extend_from_slice(&self.relay);
        b.extend_from_slice(&self.key);
        b.extend_from_slice(&self.port.to_be_bytes());
        let places = &self.places[..self.places.len().min(MOST_PLACES)];
        b.push(places.len() as u8);
        for place in places {
            match place {
                Place::Ip(IpAddr::V4(ip)) => {
                    b.push(4);
                    b.extend_from_slice(&ip.octets());
                }
                Place::Ip(IpAddr::V6(ip)) => {
                    b.push(6);
                    b.extend_from_slice(&ip.octets());
                }
                Place::Name(name) => {
                    // Never longer than 200: see [`Place::read`].
                    let name = &name.as_bytes()[..name.len().min(200)];
                    b.push(1);
                    b.push(name.len() as u8);
                    b.extend_from_slice(name);
                }
            }
        }
        let sum = Sha256::digest(&b);
        b.extend_from_slice(&sum[..4]);
        format!("{PREFIX}{}", bs58::encode(b).into_string())
    }

    /// Reads a code as it was pasted: with spaces and line breaks in it, and with or without the slashes some
    /// programs add.
    pub fn read(text: &str) -> Result<RelayCode, Bad> {
        if text.len() > MOST * 4 || !looks_like(text) {
            return Err(Bad::NotOne);
        }
        let body: String = text
            .trim_start()
            .chars()
            .skip(PREFIX.len())
            .filter(|c| !c.is_whitespace() && *c != '/')
            .collect();
        if body.len() > MOST {
            return Err(Bad::Damaged);
        }
        let b = bs58::decode(body).into_vec().map_err(|_| Bad::Damaged)?;
        let Some((said, sum)) = b.split_last_chunk::<4>() else {
            return Err(Bad::Damaged);
        };
        if Sha256::digest(said)[..4] != sum[..] {
            return Err(Bad::Damaged);
        }
        match said.first() {
            Some(&VERSION) => {}
            Some(_) => return Err(Bad::Newer),
            None => return Err(Bad::Damaged),
        }
        Self::parts(&said[1..]).ok_or(Bad::Damaged)
    }

    fn parts(mut b: &[u8]) -> Option<RelayCode> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            let (head, rest) = b.split_at_checked(n)?;
            *b = rest;
            Some(head)
        }
        let relay = take(&mut b, 32)?.try_into().ok()?;
        let access = take(&mut b, 16)?.try_into().ok()?;
        let port = u16::from_be_bytes(take(&mut b, 2)?.try_into().ok()?);
        let count = usize::from(take(&mut b, 1)?[0]);
        if port == 0 || count == 0 || count > MOST_PLACES {
            return None;
        }
        let mut places = Vec::new();
        for _ in 0..count {
            places.push(match take(&mut b, 1)?[0] {
                4 => Place::Ip(Ipv4Addr::from(<[u8; 4]>::try_from(take(&mut b, 4)?).ok()?).into()),
                6 => {
                    Place::Ip(Ipv6Addr::from(<[u8; 16]>::try_from(take(&mut b, 16)?).ok()?).into())
                }
                1 => {
                    let n = usize::from(take(&mut b, 1)?[0]);
                    Place::read(std::str::from_utf8(take(&mut b, n)?).ok()?)?
                }
                _ => return None,
            });
        }
        b.is_empty().then_some(RelayCode {
            relay,
            key: access,
            port,
            places,
        })
    }

    /// Every way to reach the relay as libp2p addresses, each ending in its ID: QUIC first, then TLS over TCP.
    pub fn addrs(&self) -> Vec<String> {
        let (id, port) = (self.id(), self.port);
        let mut out = Vec::new();
        let mut tails = vec![format!("udp/{port}/quic-v1"), format!("tcp/{port}/tls")];
        // One built into a server takes TCP as its server does, which isn't TLS.
        if port != 443 {
            tails.push(format!("tcp/{port}"));
        }
        for tail in tails {
            for place in &self.places {
                let kind = match place {
                    Place::Ip(IpAddr::V4(_)) => "ip4",
                    Place::Ip(IpAddr::V6(_)) => "ip6",
                    Place::Name(_) => "dns",
                };
                out.push(format!("/{kind}/{place}/{tail}/p2p/{id}"));
            }
        }
        out
    }
}

/// An access key's text: 32 hexadecimal digits.
pub fn key_text(key: &[u8; 16]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

/// The key a text made by [`key_text`] stands for.
pub fn key_of(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.is_ascii() {
        return None;
    }
    let mut key = [0; 16];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code() -> RelayCode {
        RelayCode {
            relay: [3; 32],
            key: [9; 16],
            port: 443,
            places: vec![
                Place::Ip("203.0.113.5".parse().unwrap()),
                Place::Ip("2001:db8::5".parse().unwrap()),
                Place::read("Relay.example.com").unwrap(),
            ],
        }
    }

    #[test]
    fn a_code_is_read_back_however_it_was_pasted() {
        let text = code().text();
        assert_eq!(RelayCode::read(&text), Ok(code()));
        let (a, b) = text.split_at(40);
        assert_eq!(RelayCode::read(&format!("  {a}\r\n   {b}\n")), Ok(code()));
        assert_eq!(
            RelayCode::read(&text.replacen(PREFIX, "WittyRelay://", 1)),
            Ok(code())
        );
        assert_eq!(relay_of(&code().id()), Some([3; 32]));
        assert!(code().id().starts_with("12D3KooW"));
        assert_eq!(code().addrs().len(), 6);
        assert!(code().addrs()[3].starts_with("/ip4/203.0.113.5/tcp/443/tls/p2p/"));
        assert!(!format!("{:?}", code()).contains("9, 9"));
    }

    #[test]
    fn a_slip_is_seen_and_said() {
        let text = code().text();
        assert_eq!(RelayCode::read(&text[..text.len() - 1]), Err(Bad::Damaged));
        assert_eq!(RelayCode::read("https://example.com"), Err(Bad::NotOne));
        assert_eq!(RelayCode::read("wittyrelay:"), Err(Bad::Damaged));
        let mut newer = vec![2; 60];
        let sum = Sha256::digest(&newer);
        newer.extend_from_slice(&sum[..4]);
        let newer = format!("{PREFIX}{}", bs58::encode(newer).into_string());
        assert_eq!(RelayCode::read(&newer), Err(Bad::Newer));
    }

    #[test]
    fn whatever_is_pasted_is_only_refused() {
        use proptest::prelude::*;
        proptest!(|(b in proptest::collection::vec(any::<u8>(), 0..200))| {
            let mut b = b;
            b.insert(0, VERSION);
            let sum = Sha256::digest(&b);
            b.extend_from_slice(&sum[..4]);
            let _ = RelayCode::read(&format!("{PREFIX}{}", bs58::encode(b).into_string()));
        });
    }
}

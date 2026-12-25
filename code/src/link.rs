// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Invitation links. A link names addresses for apps, and the hashes a browser needs besides: `w=<hash>` for the server
//! itself, `w=<last eight of a relay's ID>.<hash>` for a relay.

/// Longer isn't an invitation.
const LONGEST: usize = 8 * 1024;
const MOST_ADDRS: usize = 16;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub server: String,
    pub secret: String,
    pub name: String,
    pub addrs: Vec<String>,
}

fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let digit = |b: u8| char::from(b).to_digit(16);
                u8::try_from(digit(bytes.next()?)? * 16 + digit(bytes.next()?)?).ok()?
            }
            other => other,
        });
    }
    String::from_utf8(out).ok()
}

/// Where a browser finds what an app finds at this address.
fn for_browsers(addr: &str, server: &str, hashes: &[String]) -> Option<String> {
    let (at, rest) = addr.split_once("/quic-v1")?;
    if !at.starts_with("/ip4/") && !at.starts_with("/ip6/") {
        return None;
    }
    let relay = rest
        .split_once("/p2p-circuit")
        .and_then(|(r, _)| r.rsplit_once("/p2p/"))
        .map(|(_, id)| id);
    let hash = hashes
        .iter()
        .find_map(|h| match (relay, h.split_once('.')) {
            (None, None) => Some(h.as_str()),
            (Some(id), Some((end, hash))) => (end.len() == 8 && id.ends_with(end)).then_some(hash),
            _ => None,
        })?;
    let rest = if rest.is_empty() {
        format!("/p2p/{server}")
    } else {
        rest.to_owned()
    };
    Some(format!("{at}/webrtc-direct/certhash/{hash}{rest}"))
}

pub fn read(text: &str) -> Result<Link, &'static str> {
    const NOT_ONE: &str = "NotOne";
    let text = text.trim();
    if text.len() > LONGEST {
        return Err(NOT_ONE);
    }
    let rest = text
        .strip_prefix("wittymedia://p2p/")
        .or_else(|| text.split_once("#p2p/").map(|(_, rest)| rest))
        .ok_or(NOT_ONE)?;
    let (server, query) = rest.split_once('?').ok_or(NOT_ONE)?;
    let mut link = Link {
        server: server.to_owned(),
        ..Link::default()
    };
    let (mut said, mut hashes) = (Vec::new(), Vec::new());
    for (name, value) in query.split('&').filter_map(|p| p.split_once('=')) {
        let Some(value) = decode(value) else { continue };
        match name {
            "s" => link.secret = value,
            "n" => {
                link.name = value
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(100)
                    .collect();
            }
            "a" if said.len() < MOST_ADDRS => said.push(value),
            "w" if hashes.len() < MOST_ADDRS
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) =>
            {
                hashes.push(value);
            }
            _ => {}
        }
    }
    if crate::relay_of(server).is_none() || link.secret.is_empty() {
        return Err(NOT_ONE);
    }
    link.addrs = said
        .iter()
        .filter_map(|a| for_browsers(a, server, &hashes))
        .collect();
    if link.addrs.is_empty() {
        // From an older server, or one that can only be reached in ways a browser hasn't got.
        return Err("NotForBrowsers");
    }
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
    const RELAY: &str = "12D3KooWSCufgHzV4fCwRijfH2k3abrpAJxTKxEvN1FDuRXA2U9x";

    #[test]
    fn a_link_gives_a_browser_its_addresses() {
        let end = &RELAY[RELAY.len() - 8..];
        let q = format!(
            "{HOME}?s=abc&n=Home%20%26%20Away&a=%2Fip4%2F8.8.8.8%2Fudp%2F443%2Fquic-v1\
             &a=%2Fip4%2F9.9.9.9%2Fudp%2F443%2Fquic-v1%2Fp2p%2F{RELAY}%2Fp2p-circuit%2Fp2p%2F{HOME}\
             &a=%2Fip4%2F9.9.9.9%2Ftcp%2F443&w=uAAA&w={end}.uBBB"
        );
        let link = read(&format!("wittymedia://p2p/{q}")).expect("a link");
        assert_eq!(
            (link.secret.as_str(), link.name.as_str()),
            ("abc", "Home & Away")
        );
        assert_eq!(
            link.addrs,
            [
                format!("/ip4/8.8.8.8/udp/443/webrtc-direct/certhash/uAAA/p2p/{HOME}"),
                format!(
                    "/ip4/9.9.9.9/udp/443/webrtc-direct/certhash/uBBB/p2p/{RELAY}/p2p-circuit/p2p/{HOME}"
                ),
            ]
        );
        assert_eq!(
            read(&format!("https://example.org/connect#p2p/{q}")),
            Ok(link)
        );
        assert_eq!(
            read(&q.replace("&w=", "&x=").replacen("", "wittymedia://p2p/", 1)),
            Err("NotForBrowsers")
        );
        assert!(read("https://example.org/").is_err() && read("wittymedia://p2p/x?s=a").is_err());
    }
}

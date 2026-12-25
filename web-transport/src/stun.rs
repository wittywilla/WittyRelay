// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The little of STUN (RFC 8489) that is read and written here; the rest is str0m's.

use std::net::{IpAddr, SocketAddr};

use aws_lc_rs::hmac;

const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const USERNAME: u16 = 6;
const MESSAGE_INTEGRITY: u16 = 8;

/// What a datagram asks for.
#[derive(Debug, PartialEq)]
pub(crate) enum Asks<'a> {
    /// A browser that wants a connection, or checks the one it has: the name it made for this end, and its own.
    In(&'a str, &'a str),
    /// Only where it is seen from.
    Where([u8; 12]),
}

pub(crate) fn read(data: &[u8]) -> Option<Asks<'_>> {
    let head = data.get(..20)?;
    if head[..2] != [0, 1] || head[4..8] != COOKIE {
        return None;
    }
    let end = 20 + usize::from(u16::from_be_bytes([head[2], head[3]]));
    let mut rest = data.get(20..end)?;
    while let [t0, t1, l0, l1, after @ ..] = rest {
        let len = usize::from(u16::from_be_bytes([*l0, *l1]));
        let value = after.get(..len)?;
        if u16::from_be_bytes([*t0, *t1]) == USERNAME {
            let (ours, theirs) = std::str::from_utf8(value).ok()?.split_once(':')?;
            return ((22..=256).contains(&ours.len()) && theirs.len() <= 256)
                .then_some(Asks::In(ours, theirs));
        }
        rest = after.get(len.next_multiple_of(4)..).unwrap_or(&[]);
    }
    Some(Asks::Where(head[8..20].try_into().ok()?))
}

/// A check is signed with the password of the connection it is for, which is its name (RFC 8489, 14.5).
pub(crate) fn signed_with(data: &[u8], name: &str) -> bool {
    let mut at = 20;
    while let Some([t0, t1, l0, l1]) = data.get(at..at + 4) {
        let len = usize::from(u16::from_be_bytes([*l0, *l1]));
        if u16::from_be_bytes([*t0, *t1]) == MESSAGE_INTEGRITY {
            let Some(tag) = data.get(at + 4..at + 4 + len) else {
                return false;
            };
            // Signed with the length as if this were the end.
            let mut signed = data[..at].to_vec();
            let Ok(length) = u16::try_from(at + 4) else {
                return false;
            };
            signed[2..4].copy_from_slice(&length.to_be_bytes());
            let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, name.as_bytes());
            return hmac::verify(&key, &signed, tag).is_ok();
        }
        at += 4 + len.next_multiple_of(4);
    }
    false
}

/// The answer to [`Asks::Where`].
pub(crate) fn seen_from(id: [u8; 12], at: SocketAddr) -> Vec<u8> {
    let mut mask = COOKIE.to_vec();
    mask.extend(id);
    let (family, ip) = match at.ip() {
        IpAddr::V4(ip) => (1, ip.octets().to_vec()),
        IpAddr::V6(ip) => (2, ip.octets().to_vec()),
    };
    let len = 4 + ip.len() as u8;
    let mut out = vec![1, 1, 0, 4 + len];
    out.extend(&mask);
    // XOR-MAPPED-ADDRESS
    out.extend([0, 0x20, 0, len, 0, family]);
    out.extend((at.port() ^ 0x2112).to_be_bytes());
    out.extend(ip.iter().zip(&mask).map(|(a, b)| a ^ b));
    out
}

/// A datagram that says nothing. Sent to a browser's address, it lets that browser's own datagrams in through the router
/// this computer is behind.
pub(crate) fn nothing(id: [u8; 12]) -> Vec<u8> {
    let mut out = vec![0, 0x11, 0, 0];
    out.extend(COOKIE);
    out.extend(id);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_check_signed_with_the_name_counts() {
        // RFC 5769, 2.1: a check of ufrag evtj with this password.
        let hex = "000100582112a442b7e7a701bc34d686fa87dfae802200105354554e207465737420636c69656e74002400046e0001ff80290008932ff9b151263b36000600096576746a3a68367659202020000800149aeaa70cbfd8cb56781ef2b5b2d3f249c1b571a280280004e57a3bcf";
        let check: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        assert!(signed_with(&check, "VOkJxbRl1RmTxUk/WvJxBt"));
        assert!(!signed_with(&check, "VOkJxbRl1RmTxUk/WvJxBu"));
        for cut in 0..80 {
            assert!(!signed_with(&check[..cut], "VOkJxbRl1RmTxUk/WvJxBt"));
        }
    }

    #[test]
    fn a_plain_question_is_answered_and_a_name_is_read() {
        let mut ask = vec![0, 1, 0, 0];
        ask.extend(COOKIE);
        ask.extend([9; 12]);
        assert_eq!(read(&ask), Some(Asks::Where([9; 12])));
        // RFC 5769, 2.2: 192.0.2.1 port 32853
        let id = [
            0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        let told = seen_from(id, "192.0.2.1:32853".parse().unwrap());
        assert_eq!(told[24..], [0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        ask.extend([0, 6, 0, 27]);
        ask.extend(b"abcdefghijklmnopqrstuv:wxyz\0");
        ask[3] = 32;
        assert_eq!(read(&ask), Some(Asks::In("abcdefghijklmnopqrstuv", "wxyz")));
        for cut in 0..ask.len() {
            assert_eq!(read(&ask[..cut]), None);
        }
    }
}

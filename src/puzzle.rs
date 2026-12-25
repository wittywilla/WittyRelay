// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The small puzzle a public relay sets a server it doesn't know: a second of work for one, and a lot of work for
//! whoever wants to come as ten thousand. The relay keeps nothing for it; the answer holds for a month or two.

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How many zero bits an answer needs at a public relay: about a million tries.
pub const BITS: u32 = 20;

/// The most work a server does for a relay, whatever the relay asks: some minutes on a slow computer.
pub const MOST_BITS: u32 = 26;

const PERIOD: u64 = 30 * 24 * 3600;

/// What a server has to solve.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Puzzle {
    pub seed: String,
    pub bits: u32,
}

impl Puzzle {
    /// The puzzle for `server` at `now` (Unix seconds), `ago` months back.
    fn of(secret: &[u8; 32], server: &str, now: u64, ago: u64, bits: u32) -> Puzzle {
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("any key length");
        m.update(b"wittyrelay puzzle 1");
        m.update(&(now / PERIOD).saturating_sub(ago).to_be_bytes());
        m.update(server.as_bytes());
        let seed = crate::util::hex(&m.finalize().into_bytes()[..16]);
        Puzzle { seed, bits }
    }

    /// The one to set now.
    pub fn now(secret: &[u8; 32], server: &str, now: u64, bits: u32) -> Puzzle {
        Puzzle::of(secret, server, now, 0, bits)
    }

    fn fits(&self, answer: u64) -> bool {
        let mut h = Sha256::new();
        h.update(self.seed.as_bytes());
        h.update(answer.to_be_bytes());
        let out = h.finalize();
        let mut head = [0u8; 8];
        head.copy_from_slice(&out[..8]);
        u64::from_be_bytes(head).leading_zeros() >= self.bits.min(64)
    }

    /// Solves it, on the calling thread. None when it asks for more work than a relay may.
    pub fn solve(&self) -> Option<u64> {
        if self.bits > MOST_BITS || self.seed.len() > 128 {
            return None;
        }
        (0..u64::MAX).find(|n| self.fits(*n))
    }
}

/// Whether `answer` solves the puzzle of this month or the one before.
pub fn solved(secret: &[u8; 32], server: &str, now: u64, bits: u32, answer: u64) -> bool {
    (0..2).any(|ago| Puzzle::of(secret, server, now, ago, bits).fits(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_one_servers_and_lasts_a_month_at_least() {
        let (secret, now) = ([7; 32], 100 * PERIOD);
        let answer = Puzzle::now(&secret, "a", now, 12).solve().unwrap();
        assert!(solved(&secret, "a", now, 12, answer));
        assert!(solved(&secret, "a", now + PERIOD, 12, answer));
        assert!(!solved(&secret, "a", now + 2 * PERIOD, 12, answer));
        assert!(!solved(&secret, "b", now, 12, answer));
        let greedy = Puzzle {
            seed: "x".into(),
            bits: 40,
        };
        assert_eq!(greedy.solve(), None);
    }
}

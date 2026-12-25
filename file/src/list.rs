// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The list of public relays: a small text file signed by whoever keeps it. A server takes it only with a signature
//! of a key it was built with, only while it is fresh, and never an older one than it had.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use wittyrelay_code::RelayCode;

const HEAD: &str = "wittyrelay-list 1";

/// The longest list that is read.
pub const MOST_BYTES: usize = 256 << 10;
const MOST_RELAYS: usize = 500;

/// One relay for everybody.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Entry {
    /// Its public code: where it is, and no key.
    pub code: String,
    pub name: String,
    pub region: String,
    pub contact: String,
    pub rules: String,
    pub privacy: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct List {
    /// When it was signed, in Unix seconds. A later one takes its place.
    pub made: i64,
    /// Not to be used after this.
    pub until: i64,
    pub relays: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BadList {
    #[error("this isn't a list of public relays")]
    NotOne,
    #[error("the list isn't signed by whoever keeps it")]
    Signature,
    #[error("the list is too old")]
    Old,
    #[error("{0}")]
    Entry(String),
}

fn signed(json: &[u8]) -> Vec<u8> {
    [HEAD.as_bytes(), b"\n", json].concat()
}

impl List {
    /// Refuses entries nobody could use.
    fn check(&self) -> Result<(), BadList> {
        if self.relays.len() > MOST_RELAYS {
            return Err(BadList::Entry(format!("more than {MOST_RELAYS} relays")));
        }
        for r in &self.relays {
            let bad = |what: &str| Err(BadList::Entry(format!("{}: {what}", r.name)));
            match RelayCode::read(&r.code) {
                Ok(code) if code.key == [0; 16] => {}
                Ok(_) => return bad("this is the code of a private relay"),
                Err(_) => return bad("its code can't be read"),
            }
            if r.name.trim().is_empty() || r.contact.trim().is_empty() {
                return bad("a name and a contact are needed");
            }
            for text in [&r.name, &r.region, &r.contact, &r.rules, &r.privacy] {
                if text.chars().count() > 200 || text.chars().any(char::is_control) {
                    return bad("a text is too long or has signs that don't belong there");
                }
            }
            for page in [&r.rules, &r.privacy] {
                if !page.is_empty() && !page.starts_with("https://") {
                    return bad("its pages must begin with https://");
                }
            }
        }
        Ok(())
    }

    /// The file.
    pub fn sign(&self, key: &[u8; 32]) -> Result<String, BadList> {
        self.check()?;
        let json = serde_json::to_vec(self).map_err(|_| BadList::NotOne)?;
        let signature = SigningKey::from_bytes(key).sign(&signed(&json));
        Ok(format!(
            "{HEAD}\n{}\n{}\n",
            B64.encode(&json),
            B64.encode(signature.to_bytes())
        ))
    }

    /// Reads a file signed by one of `keys`, at `now`, that was made no earlier than `since`.
    pub fn read(text: &str, keys: &[[u8; 32]], now: i64, since: i64) -> Result<List, BadList> {
        if text.len() > MOST_BYTES {
            return Err(BadList::NotOne);
        }
        let mut lines = text.lines().map(str::trim);
        let (Some(HEAD), Some(json), Some(signature)) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(BadList::NotOne);
        };
        let json = B64.decode(json).map_err(|_| BadList::NotOne)?;
        let signature = B64
            .decode(signature)
            .ok()
            .and_then(|s| Signature::from_slice(&s).ok())
            .ok_or(BadList::Signature)?;
        let message = signed(&json);
        let good = keys.iter().any(|key| {
            VerifyingKey::from_bytes(key)
                .is_ok_and(|key| key.verify_strict(&message, &signature).is_ok())
        });
        if !good {
            return Err(BadList::Signature);
        }
        let list: List = serde_json::from_slice(&json).map_err(|_| BadList::NotOne)?;
        if list.until < now || list.made < since {
            return Err(BadList::Old);
        }
        list.check()?;
        Ok(list)
    }
}

/// The public half of a signing key.
pub fn public_half(key: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(key).verifying_key().to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wittyrelay_code::Place;

    #[test]
    fn a_list_is_taken_only_as_it_was_signed_and_while_it_is_fresh() {
        let code = RelayCode {
            relay: public_half(&[3; 32]),
            key: [0; 16],
            port: 443,
            places: vec![Place::read("relay.example.com").unwrap()],
        };
        let entry = Entry {
            code: code.text(),
            name: "Example".into(),
            contact: "relay@example.com".into(),
            ..Entry::default()
        };
        let list = List {
            made: 100,
            until: 200,
            relays: vec![entry.clone()],
        };
        let key = [7; 32];
        let keys = [public_half(&key)];
        let text = list.sign(&key).unwrap();
        assert_eq!(List::read(&text, &keys, 150, 100).as_ref(), Ok(&list));
        assert_eq!(List::read(&text, &keys, 201, 0), Err(BadList::Old));
        assert_eq!(List::read(&text, &keys, 150, 101), Err(BadList::Old));
        assert_eq!(
            List::read(&text, &[public_half(&[8; 32])], 150, 0),
            Err(BadList::Signature)
        );
        assert_eq!(List::read(&text, &[], 150, 0), Err(BadList::Signature));
        let other = List {
            until: 900,
            ..list.clone()
        }
        .sign(&key)
        .unwrap();
        let swapped: Vec<&str> = [other.lines().nth(1), text.lines().nth(2)]
            .into_iter()
            .flatten()
            .collect();
        let swapped = format!("{HEAD}\n{}\n", swapped.join("\n"));
        assert_eq!(List::read(&swapped, &keys, 150, 0), Err(BadList::Signature));

        // A private relay's code must never end up in it.
        let private = RelayCode {
            key: [1; 16],
            ..code
        }
        .text();
        let list = List {
            relays: vec![Entry {
                code: private,
                ..entry
            }],
            ..list
        };
        assert!(list.sign(&key).is_err());
    }
}

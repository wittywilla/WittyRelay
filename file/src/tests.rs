// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

use ed25519_dalek::{Signer, SigningKey};

use super::*;

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn invitation() -> Contents {
    let code = wittyrelay_code::RelayCode {
        relay: key().verifying_key().to_bytes(),
        key: [0; 16],
        port: 1,
        places: Vec::new(),
    };
    Contents {
        kind: Kind::Invite,
        server: Server {
            id: code.id(),
            name: "Home".into(),
            color: "#7c3aed".into(),
            picture: String::new(),
        },
        addrs: vec!["/ip4/203.0.113.5/udp/24000/quic-v1".into()],
        invite: Some(Invitation {
            secret: "abcdefghijklmnopqrstuv".into(),
            until: 2_000_000_000,
            uses: 1,
            asks: true,
            profile: "Sam".into(),
            administrator: false,
        }),
        relay: None,
        from: "Willa".into(),
        made: 1_900_000_000,
        protected: false,
        must: Vec::new(),
    }
}

fn made(password: Option<&str>) -> Vec<u8> {
    invitation()
        .write(password, |text| key().sign(text).to_bytes())
        .unwrap()
}

/// The same body with other JSON in it, signed as the maker would.
fn with_json(json: &str) -> Vec<u8> {
    let mut body = (json.len() as u32).to_be_bytes().to_vec();
    body.extend(json.as_bytes());
    body.extend(key().sign(&[SIGNED, json.as_bytes()].concat()).to_bytes());
    let full = body.len().next_multiple_of(BLOCK);
    body.resize(full, 0);
    [&MAGIC[..], &[1, 0], &body].concat()
}

#[test]
fn a_file_is_read_as_it_was_made() {
    let Opened::Open(read) = open(&made(None)).unwrap() else {
        panic!("not locked")
    };
    assert_eq!(*read, invitation());
    let bytes = made(Some("river stone lamp quiet orbit tin"));
    assert!(
        !bytes.windows(4).any(|w| w == b"Home"),
        "nothing can be read without the password"
    );
    let Opened::Locked(locked) = open(&bytes).unwrap() else {
        panic!("locked")
    };
    assert_eq!(
        locked.unlock("river stone lamp quiet orbit").unwrap_err(),
        Bad::Password
    );
    let read = locked
        .unlock("  River stone-lamp  quiet orbit tin ")
        .unwrap();
    assert_eq!(
        read,
        Contents {
            protected: true,
            ..invitation()
        }
    );
    assert!(
        !format!("{read:?}").contains("abcdefgh"),
        "the secret is in no log"
    );
}

#[test]
fn a_changed_file_is_refused() {
    let bytes = made(None);
    // Any byte that is changed, and any that is missing or added.
    for at in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[at] ^= 1;
        assert!(open(&bad).is_err(), "byte {at}");
    }
    for len in (0..bytes.len()).step_by(7) {
        assert!(open(&bytes[..len]).is_err());
    }
    assert!(open(&[&bytes[..], &[0; BLOCK]].concat()).is_err());
    assert!(open(&vec![0; MOST + 1]).is_err());
    let locked = made(Some("a long password"));
    let mut bad = locked.clone();
    *bad.last_mut().unwrap() ^= 1;
    let Opened::Locked(l) = open(&bad).unwrap() else {
        panic!("locked")
    };
    assert_eq!(l.unlock("a long password").unwrap_err(), Bad::Password);
    // One that asks for more memory than version 1 does is never tried.
    let mut greedy = locked;
    greedy[HEAD] = 0x7f;
    assert_eq!(open(&greedy).unwrap_err(), Bad::Newer);
}

#[test]
fn a_locked_file_does_not_become_an_open_one() {
    let json = serde_json::to_string(&Contents {
        protected: true,
        ..invitation()
    })
    .unwrap();
    assert_eq!(open(&with_json(&json)).unwrap_err(), Bad::Damaged);
}

#[test]
fn what_a_newer_file_adds_is_kept_to_or_said() {
    let json = serde_json::to_string(&invitation()).unwrap();
    let more = |add: &str| open(&with_json(&json.replacen('{', &format!("{{{add},"), 1)));
    assert!(
        more(r#""later":1"#).is_ok(),
        "a field this reader doesn't know is left aside"
    );
    assert_eq!(
        more(r#""must":["device"],"device":"x""#).unwrap_err(),
        Bad::Newer
    );
    assert_eq!(
        more(r#""made":5"#).unwrap_err(),
        Bad::Damaged,
        "no field twice"
    );
}

#[test]
fn a_file_for_a_relay_holds_a_code() {
    let code = wittyrelay_code::RelayCode {
        relay: [9; 32],
        key: [1; 16],
        port: 443,
        places: vec![wittyrelay_code::Place::read("203.0.113.5").unwrap()],
    };
    let relay = |text: String| Contents {
        kind: Kind::Relay,
        invite: None,
        relay: Some(text),
        ..invitation()
    };
    let sign = |text: &[u8]| key().sign(text).to_bytes();
    assert!(open(&relay(code.text()).write(None, sign).unwrap()).is_ok());
    assert_eq!(
        relay("wittyrelay:nonsense".into())
            .write(None, sign)
            .unwrap_err(),
        Bad::TooMuch
    );
}

#[test]
fn passwords_are_one_text_on_every_keyboard() {
    assert_eq!(normal(" Cafe\u{301}  im–Hof "), normal("Café im-Hof"));
    assert_ne!(
        normal("Secret Of Mine"),
        normal("secret of mine"),
        "three words keep their capitals"
    );
    assert_eq!(normal("One two THREE four").unwrap(), "one two three four");
    assert!(normal("a\u{7}b").is_err() && normal(&"x".repeat(257)).is_err());
    let words = made_words().unwrap();
    assert_eq!(
        (words.split(' ').count(), normal(&words).unwrap()),
        (6, words.clone())
    );
    assert_ne!(words, made_words().unwrap());
}

#[test]
fn names_that_look_alike_are_seen() {
    for other in ["home", "H\u{200b}ome", "Hоme", "Ｈｏｍｅ", "Home "] {
        assert!(look_alike("Home", other), "{other:?}");
    }
    assert!(!look_alike("Home", "Homer") && !look_alike("", " "));
}

proptest::proptest! {
    #[test]
    fn nothing_makes_it_panic(bytes in proptest::collection::vec(0_u8.., 0..3000), head in 0..3) {
        let head: &[u8] = [&[][..], &MAGIC, b"\x89WRELAY\n\x01\x00"][head as usize];
        let _ = open(&[head, &bytes].concat());
    }
}

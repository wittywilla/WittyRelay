// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The `.wittyrelay` file: an invitation to one server, or a relay's code for a server, in a file that can be sent.
//! `docs/FILE.md` describes it for whoever wants to read one with other software.
//!
//! What is in it is signed with the key of the server that made it, and locked with a password unless whoever made it
//! chose not to. The signature shows that nobody changed the file, never that its maker is who they say they are.

mod password;

pub mod list;

use base64::{Engine, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use password::{NotAPassword, SHORTEST, made_words, normal};

/// The file's ending, without the dot.
pub const ENDING: &str = "wittyrelay";
/// Its media type.
pub const MEDIA_TYPE: &str = "application/vnd.wittyrelay";
/// What every file begins with.
pub const MAGIC: [u8; 8] = *b"\x89WRELAY\n";
const VERSION: u8 = 1;
/// No file is larger; anything that is isn't read.
pub const MOST: usize = 128 * 1024;
/// The largest picture, in bytes.
pub const MOST_PICTURE: usize = 32 * 1024;
/// The most addresses.
pub const MOST_ADDRS: usize = 16;

/// Argon2id's settings. Version 1 has these and no others, so a file can't ask a small device for too much.
const MEMORY: u32 = 64 * 1024;
const PASSES: u8 = 3;
const LANES: u8 = 1;
const SALT: usize = 16;
const NONCE: usize = 24;
/// Magic, version, protection.
const HEAD: usize = 10;
/// The head of a locked file: those, the settings, the salt and the nonce.
const LOCKED_HEAD: usize = HEAD + 4 + 1 + 1 + SALT + NONCE;
/// What the signature is over, before the contents.
const SIGNED: &[u8] = b"wittyrelay file 1\n";
/// Contents are filled up to a multiple of this, so that the size of a locked file says little.
const BLOCK: usize = 1024;
/// The names in `must` this reader keeps to.
const KNOWN: &[&str] = &[];

/// What a file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Lets a device in to a server.
    Invite,
    /// Lets a server use a relay.
    Relay,
}

/// The server a file is from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// Its ID, which is its key: the signature is checked with it.
    pub id: String,
    pub name: String,
    /// `#rrggbb`, or nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub color: String,
    /// A small picture (JPEG, PNG or WebP), base64.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub picture: String,
}

/// The invitation in a file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invitation {
    /// What the server is shown. Secret.
    pub secret: String,
    /// When it runs out, in Unix seconds.
    pub until: i64,
    /// How many devices it lets in.
    pub uses: u32,
    /// An administrator is asked before a device is let in.
    pub asks: bool,
    /// The name of the profile a device is signed in as.
    pub profile: String,
    /// That profile may change everything on the server.
    #[serde(default)]
    pub administrator: bool,
}

/// Without the secret.
impl std::fmt::Debug for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invitation")
            .field("until", &self.until)
            .field("uses", &self.uses)
            .finish_non_exhaustive()
    }
}

/// What is in a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contents {
    pub kind: Kind,
    pub server: Server,
    /// Where the server can be found, the best first, as libp2p addresses. Ways through a relay name the relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<Invitation>,
    /// The relay's code. Secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// Who made it, as they chose to be called.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// When, in Unix seconds.
    pub made: i64,
    /// It was made with a password: without one it isn't the file that was made.
    #[serde(default)]
    pub protected: bool,
    /// Names of fields a reader has to keep to. One that doesn't know them all doesn't read on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub must: Vec<String>,
}

/// Why a file can't be used, in words for the person who opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Bad {
    #[error("That isn't a .wittyrelay file.")]
    NotOne,
    #[error("This file is from a newer version. Update this app first.")]
    Newer,
    #[error(
        "The password isn't right, or the file was damaged on its way. Check the password, then ask for a new file."
    )]
    Password,
    #[error("This file is damaged or was changed after it was made. Ask for a new one.")]
    Damaged,
    #[error("There isn't enough free memory on this device to open the file.")]
    Memory,
    /// Only when making one.
    #[error("There is too much in it for a file.")]
    TooMuch,
}

/// A file that was read.
#[derive(Debug)]
pub enum Opened {
    /// It is locked: [`Locked::unlock`] asks for its password.
    Locked(Locked),
    Open(Box<Contents>),
}

/// A locked file. Nothing about it can be known without the password.
pub struct Locked {
    bytes: Vec<u8>,
}

impl std::fmt::Debug for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Locked")
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Reads a file. Takes no more memory than the file itself.
pub fn open(bytes: &[u8]) -> Result<Opened, Bad> {
    if bytes.len() > MOST || bytes.len() < HEAD || bytes[..MAGIC.len()] != MAGIC {
        return Err(Bad::NotOne);
    }
    if bytes[8] != VERSION {
        return Err(Bad::Newer);
    }
    match bytes[9] {
        0 => Ok(Opened::Open(Box::new(contents(&bytes[HEAD..], false)?))),
        1 if bytes.len() <= LOCKED_HEAD => Err(Bad::Damaged),
        1 if bytes[HEAD..HEAD + 6] != settings() => Err(Bad::Newer),
        1 => Ok(Opened::Locked(Locked {
            bytes: bytes.to_vec(),
        })),
        _ => Err(Bad::Newer),
    }
}

impl Locked {
    /// Opens it. Takes 64 MiB and, on a slow television, some seconds: do it off the screen's thread, one at a time.
    pub fn unlock(&self, password: &str) -> Result<Contents, Bad> {
        let password = normal(password).map_err(|_| Bad::Password)?;
        let (head, sealed) = self.bytes.split_at(LOCKED_HEAD);
        let (salt, nonce) = head[HEAD + 6..].split_at(SALT);
        let cipher = cipher(&password, salt)?;
        let nonce = XNonce::try_from(nonce).map_err(|_| Bad::Damaged)?;
        let body = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: sealed,
                    aad: head,
                },
            )
            .map_err(|_| Bad::Password)?;
        contents(&Zeroizing::new(body), true)
    }
}

fn settings() -> [u8; 6] {
    let m = MEMORY.to_be_bytes();
    [m[0], m[1], m[2], m[3], PASSES, LANES]
}

fn cipher(password: &str, salt: &[u8]) -> Result<XChaCha20Poly1305, Bad> {
    let params = argon2::Params::new(MEMORY, PASSES.into(), LANES.into(), Some(32))
        .map_err(|_| Bad::Memory)?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; 32]);
    // Memory is asked for so that a device without it says so instead of ending the app.
    let mut memory = Vec::new();
    memory
        .try_reserve_exact(MEMORY as usize)
        .map_err(|_| Bad::Memory)?;
    memory.resize(MEMORY as usize, argon2::Block::default());
    argon
        .hash_password_into_with_memory(password.as_bytes(), salt, &mut *key, &mut memory)
        .map_err(|_| Bad::Memory)?;
    XChaCha20Poly1305::new_from_slice(&*key).map_err(|_| Bad::Memory)
}

/// Checks and reads the plain body: a length, that much JSON, the signature, and zeros.
fn contents(body: &[u8], locked: bool) -> Result<Contents, Bad> {
    let (len, rest) = body.split_first_chunk::<4>().ok_or(Bad::Damaged)?;
    let len = u32::from_be_bytes(*len) as usize;
    if len > MOST {
        return Err(Bad::Damaged);
    }
    let (json, rest) = rest.split_at_checked(len).ok_or(Bad::Damaged)?;
    let (signature, filling) = rest.split_first_chunk::<64>().ok_or(Bad::Damaged)?;
    if !body.len().is_multiple_of(BLOCK)
        || filling.len() >= BLOCK
        || filling.iter().any(|b| *b != 0)
    {
        return Err(Bad::Damaged);
    }
    // What a newer file must have kept to comes before the rest, which this reader may not understand.
    #[derive(Deserialize)]
    struct Must {
        #[serde(default)]
        must: Vec<String>,
    }
    let must: Must = serde_json::from_slice(json).map_err(|_| Bad::Damaged)?;
    if must.must.iter().any(|m| !KNOWN.contains(&m.as_str())) {
        return Err(Bad::Newer);
    }
    let read: Contents = serde_json::from_slice(json).map_err(|_| Bad::Damaged)?;
    let key = wittyrelay_code::relay_of(&read.server.id).ok_or(Bad::Damaged)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| Bad::Damaged)?;
    key.verify_strict(&[SIGNED, json].concat(), &Signature::from_bytes(signature))
        .map_err(|_| Bad::Damaged)?;
    if read.protected != locked || !read.sound() {
        return Err(Bad::Damaged);
    }
    Ok(read)
}

impl Contents {
    /// Whether it holds what its kind needs, within the limits.
    fn sound(&self) -> bool {
        let color = &self.server.color;
        let color = color.is_empty()
            || (color.len() == 7
                && color.starts_with('#')
                && color[1..].bytes().all(|b| b.is_ascii_hexdigit()));
        let has = match self.kind {
            Kind::Invite => self.invite.as_ref().is_some_and(|i| {
                (16..=64).contains(&i.secret.len())
                    && i.secret
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    && i.uses >= 1
                    && i.profile.len() <= 200
            }),
            Kind::Relay => self
                .relay
                .as_ref()
                .is_some_and(|r| wittyrelay_code::RelayCode::read(r).is_ok()),
        };
        has && color
            && self.server.name.len() <= 200
            && self.from.len() <= 200
            && self.addrs.len() <= MOST_ADDRS
            && self.addrs.iter().all(|a| a.len() <= 300)
            && self.picture().is_some_and(|p| p.len() <= MOST_PICTURE)
    }

    /// The server's picture; empty when there is none.
    pub fn picture(&self) -> Option<Vec<u8>> {
        STANDARD.decode(&self.server.picture).ok()
    }

    /// Makes the file, signed by `sign`, which is given what to sign with the server's key. `password` locks it.
    pub fn write(
        mut self,
        password: Option<&str>,
        sign: impl FnOnce(&[u8]) -> [u8; 64],
    ) -> Result<Vec<u8>, Bad> {
        self.protected = password.is_some();
        self.must = Vec::new();
        if !self.sound() {
            return Err(Bad::TooMuch);
        }
        let json = Zeroizing::new(serde_json::to_vec(&self).map_err(|_| Bad::TooMuch)?);
        let signature = sign(&[SIGNED, &json].concat());
        let mut body = Zeroizing::new(Vec::with_capacity(json.len() + 68 + BLOCK));
        body.extend_from_slice(&(json.len() as u32).to_be_bytes());
        body.extend_from_slice(&json);
        body.extend_from_slice(&signature);
        let full = body.len().next_multiple_of(BLOCK);
        body.resize(full, 0);
        let mut out = MAGIC.to_vec();
        out.extend([VERSION, u8::from(self.protected)]);
        match password {
            None => out.extend_from_slice(&body),
            Some(password) => {
                let password = normal(password).map_err(|_| Bad::Password)?;
                let mut random = [0_u8; SALT + NONCE];
                getrandom::fill(&mut random).map_err(|_| Bad::Memory)?;
                out.extend(settings());
                out.extend(random);
                let cipher = cipher(&password, &random[..SALT])?;
                let nonce = XNonce::try_from(&random[SALT..]).map_err(|_| Bad::Memory)?;
                let sealed = cipher
                    .encrypt(
                        &nonce,
                        Payload {
                            msg: &body,
                            aad: &out,
                        },
                    )
                    .map_err(|_| Bad::Memory)?;
                out.extend(sealed);
            }
        }
        if out.len() > MOST {
            Err(Bad::TooMuch)
        } else {
            Ok(out)
        }
    }
}

/// Whether two names look alike to a person: letters that only seem the same, capitals and what can't be seen left
/// aside. For warning that a server with a familiar name is another one.
pub fn look_alike(a: &str, b: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    let folded = |text: &str| -> String {
        let plain: String = text.nfkc().filter(|c| c.is_alphanumeric()).collect();
        // Twice, as what a capital looks like can differ from what its small letter does.
        let small: String = plain.to_lowercase();
        unicode_security::skeleton(&small)
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let (a, b) = (folded(a), folded(b));
    !a.is_empty() && a == b
}

#[cfg(test)]
mod tests;

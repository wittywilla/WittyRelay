// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay codes given out, kept in `codes.json` in the data folder: what each is called, which servers came in
//! with it, and how many may. Taking one back ends what those servers have open.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::code::{key_of, key_text};
use crate::registry::clean_name;
use crate::util::fill_random;

/// How many servers one code lets in when nothing else is said: a home, a second one, and a few friends'.
pub const SERVERS: u32 = 5;
/// The most codes a relay keeps.
const MOST: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    /// What it is called by on the command line and the page: four letters.
    id: String,
    name: String,
    /// Secret: the access key in the code.
    key: String,
    /// When it was made, in Unix seconds.
    made: u64,
    /// How many servers it lets in.
    most: u32,
    #[serde(default)]
    servers: Vec<String>,
}

/// A code as it is listed: without what lets a server in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub made: u64,
    pub most: u32,
    /// How many servers came in with it.
    pub servers: usize,
}

/// What a key a server shows comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    In,
    /// No code has this key: it was mistyped, or taken back.
    Unknown,
    /// The code has let in as many servers as it may.
    Full,
}

/// A code that is kept elsewhere: by the server this relay is built into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Given {
    pub id: String,
    /// The access key in the code, as [`key_text`] writes it. Secret.
    pub key: String,
    /// How many servers it lets in.
    pub most: u32,
    /// The servers that came in with it.
    pub servers: Vec<PeerId>,
}

/// Told the code's ID and the server, when a server comes in with a code for the first time.
pub type Joined = Box<dyn Fn(&str, &PeerId) + Send + Sync>;

pub struct Codes {
    path: Option<PathBuf>,
    joined: Option<Joined>,
    list: Mutex<Vec<Kept>>,
}

impl Codes {
    /// The codes kept in this folder. A file that can't be read is an error: a relay that forgot its codes would
    /// turn every server away without saying why.
    pub fn open(dir: &str) -> Result<Codes, String> {
        let path = Path::new(dir).join("codes.json");
        let list = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| format!("{} can't be read: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("{} can't be read: {e}", path.display())),
        };
        Ok(Codes {
            path: Some(path),
            joined: None,
            list: Mutex::new(list),
        })
    }

    /// Codes kept nowhere, for a relay that has none and for tests.
    pub fn none() -> Codes {
        Codes {
            path: None,
            joined: None,
            list: Mutex::new(Vec::new()),
        }
    }

    /// Codes that someone else keeps, who is told which servers come in with them.
    pub fn told(joined: Joined) -> Codes {
        Codes {
            joined: Some(joined),
            ..Codes::none()
        }
    }

    /// Takes these codes and no others from now on. Returns the servers that no code lets in any more.
    pub fn give(&self, given: Vec<Given>) -> Vec<PeerId> {
        let next: Vec<Kept> = given
            .into_iter()
            .map(|g| Kept {
                id: g.id,
                name: String::new(),
                key: g.key,
                made: 0,
                most: g.most,
                servers: g.servers.iter().map(ToString::to_string).collect(),
            })
            .collect();
        let mut list = self.list.lock().unwrap();
        // One that came in a moment ago may not be in what was given yet: it stays while its code does.
        let mut next = next;
        for kept in &mut next {
            let before = list.iter().find(|k| k.id == kept.id && k.key == kept.key);
            for server in before.into_iter().flat_map(|k| &k.servers) {
                if !kept.servers.contains(server) {
                    kept.servers.push(server.clone());
                }
            }
        }
        let still = |s: &String| next.iter().any(|k| k.servers.contains(s));
        let gone = list
            .iter()
            .flat_map(|k| &k.servers)
            .filter(|s| !still(s))
            .filter_map(|s| s.parse().ok())
            .collect();
        *list = next;
        gone
    }

    fn keep(&self, list: &[Kept]) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            crate::settings::make_private_dir(dir).map_err(|e| e.to_string())?;
        }
        crate::settings::write_atomic(path, text.as_bytes())
            .map_err(|e| format!("the code can't be kept in {}: {e}", path.display()))
    }

    /// Makes a code and returns its ID and key.
    pub fn make(&self, name: &str, most: u32) -> Result<(String, [u8; 16]), String> {
        let mut key = [0; 16];
        fill_random(&mut key);
        self.make_with(name, most, key)
    }

    /// The same with a key made elsewhere: by the server that wrote the line this relay was installed with. It is
    /// used once: a code that was taken back doesn't come back with the next start.
    pub fn first(&self, key: [u8; 16]) -> Result<(), String> {
        if self.path.as_ref().is_some_and(|p| p.exists()) || !self.list.lock().unwrap().is_empty() {
            return Ok(());
        }
        self.make_with("", SERVERS, key).map(|_| ())
    }

    fn make_with(
        &self,
        name: &str,
        most: u32,
        key: [u8; 16],
    ) -> Result<(String, [u8; 16]), String> {
        let mut list = self.list.lock().unwrap();
        if list.len() >= MOST {
            return Err("There are too many codes. Take back one that isn't used.".into());
        }
        let id = loop {
            let mut b = [0; 4];
            fill_random(&mut b);
            // No letters that make words or look like digits.
            let id: String = b
                .iter()
                .map(|b| char::from(b"bcdfghjkmnpqrstvwxz"[usize::from(*b) % 19]))
                .collect();
            if !list.iter().any(|k| k.id == id) {
                break id;
            }
        };
        let name = Some(clean_name(name, 60))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "My servers".into());
        let made = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let kept = Kept {
            id: id.clone(),
            name,
            key: key_text(&key),
            made,
            most: most.clamp(1, 1000),
            servers: Vec::new(),
        };
        let mut next = list.clone();
        next.push(kept);
        self.keep(&next)?;
        *list = next;
        Ok((id, key))
    }

    /// The key of a code, to show the code again: the one with this ID, or the first one.
    pub fn key(&self, id: Option<&str>) -> Option<(String, [u8; 16])> {
        let list = self.list.lock().unwrap();
        let kept = list.iter().find(|k| id.is_none_or(|id| k.id == id))?;
        Some((kept.id.clone(), key_of(&kept.key)?))
    }

    pub fn list(&self) -> Vec<Listed> {
        let list = self.list.lock().unwrap();
        list.iter()
            .map(|k| Listed {
                id: k.id.clone(),
                name: k.name.clone(),
                made: k.made,
                most: k.most,
                servers: k.servers.len(),
            })
            .collect()
    }

    /// Takes a code back and returns the servers it had let in, or `None` when there is no such code.
    pub fn take_back(&self, id: &str) -> Result<Option<Vec<PeerId>>, String> {
        let mut list = self.list.lock().unwrap();
        let Some(at) = list.iter().position(|k| k.id == id) else {
            return Ok(None);
        };
        let mut next = list.clone();
        let gone = next.remove(at);
        self.keep(&next)?;
        *list = next;
        Ok(Some(
            gone.servers.iter().filter_map(|s| s.parse().ok()).collect(),
        ))
    }

    /// Whether this key lets this server in; the server is remembered with the code.
    pub fn admits(&self, key: &str, peer: &PeerId) -> Verdict {
        let mut list = self.list.lock().unwrap();
        // Every code is looked at, so that how long it takes says nothing.
        let mut found = None;
        for (i, k) in list.iter().enumerate() {
            if k.key.as_bytes().ct_eq(key.as_bytes()).unwrap_u8() == 1 {
                found = Some(i);
            }
        }
        let Some(i) = found else {
            return Verdict::Unknown;
        };
        let server = peer.to_string();
        if list[i].servers.contains(&server) {
            return Verdict::In;
        }
        if list[i].servers.len() >= list[i].most as usize {
            return Verdict::Full;
        }
        if let Some(joined) = &self.joined {
            joined(&list[i].id, peer);
        }
        list[i].servers.push(server);
        // A disk that is full keeps nobody out: the server is counted again after a restart.
        let _ = self.keep(&list);
        Verdict::In
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_lets_in_its_servers_until_it_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().display().to_string();
        let codes = Codes::open(&dir).unwrap();
        let (id, key) = codes.make("Home", 2).unwrap();
        let (a, b, c) = (PeerId::random(), PeerId::random(), PeerId::random());
        let key = key_text(&key);
        assert_eq!(codes.admits(&key, &a), Verdict::In);
        assert_eq!(codes.admits(&key, &a), Verdict::In);
        assert_eq!(codes.admits(&key, &b), Verdict::In);
        assert_eq!(codes.admits(&key, &c), Verdict::Full);
        assert_eq!(codes.admits("", &a), Verdict::Unknown);
        // After a restart it is all still so.
        let codes = Codes::open(&dir).unwrap();
        assert_eq!(
            (codes.list()[0].servers, codes.admits(&key, &c)),
            (2, Verdict::Full)
        );
        assert_eq!(codes.take_back("nope").unwrap(), None);
        assert_eq!(codes.take_back(&id).unwrap().unwrap().len(), 2);
        assert_eq!(codes.admits(&key, &a), Verdict::Unknown);
        assert_eq!(
            Codes::open(&dir).unwrap().admits(&key, &a),
            Verdict::Unknown
        );
    }

    #[test]
    fn a_broken_file_is_said() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("codes.json"), "[{").unwrap();
        assert!(Codes::open(&dir.path().display().to_string()).is_err());
    }
}

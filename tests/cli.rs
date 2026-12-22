// SPDX-License-Identifier: AGPL-3.0-or-later
//! REL-001..007 and REL-048: the command line and the graceful stop, on the built binary.
use std::io::Write;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

fn bin(dir: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_wittyrelay"));
    c.env_clear()
        .env("WITTYRELAY_DATA_DIR", dir)
        .env("WITTYRELAY_CONFIG", "")
        .env("WITTYRELAY_ACCESS", "open")
        .stdin(Stdio::null());
    // Windows sockets need the system folder's name, which env_clear took.
    if let Some(root) = std::env::var_os("SystemRoot") {
        c.env("SystemRoot", root);
    }
    c
}

fn run(dir: &std::path::Path, args: &[&str]) -> (i32, String) {
    let o = bin(dir).args(args).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

#[test]
fn key_prints_24_random_bytes_as_base64url() {
    let d = tempfile::tempdir().unwrap();
    let (code, a) = run(d.path(), &["key"]);
    let (_, b) = run(d.path(), &["key"]);
    assert_eq!(code, 0);
    assert_eq!(a.trim().len(), 32);
    assert!(
        a.trim()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
    assert_ne!(a, b);
}

#[test]
fn id_creates_the_identity_once_and_repeats_it() {
    let d = tempfile::tempdir().unwrap();
    let (c1, a) = run(d.path(), &["id"]);
    let (c2, b) = run(d.path(), &["id"]);
    assert!(c1 == 0 && c2 == 0);
    assert!(a.trim().starts_with("12D3KooW"), "{a}");
    assert_eq!(a, b);
    assert!(d.path().join("identity.key").exists());
}

#[test]
fn version_and_help_in_every_spelling() {
    let d = tempfile::tempdir().unwrap();
    for v in ["version", "-version", "--version"] {
        let (c, o) = run(d.path(), &[v]);
        assert!(c == 0 && o.starts_with("wittyrelay "), "{v}: {o}");
    }
    for h in ["help", "-h", "--help"] {
        let (c, o) = run(d.path(), &[h]);
        assert!(c == 0 && o.contains("admin-password"), "{h}: {o}");
    }
    assert_eq!(run(d.path(), &["nonsense"]).0, 2);
}

#[test]
fn health_fails_when_nothing_listens() {
    let d = tempfile::tempdir().unwrap();
    let o = bin(d.path())
        .env("WITTYRELAY_HTTP", "127.0.0.1:1")
        .arg("health")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
}

fn admin_password(dir: &std::path::Path, pw: &str) -> i32 {
    let mut c = bin(dir)
        .arg("admin-password")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(pw.as_bytes()).unwrap();
    c.wait().unwrap().code().unwrap_or(-1)
}

#[test]
fn admin_password_needs_ten_characters() {
    let d = tempfile::tempdir().unwrap();
    assert_ne!(admin_password(d.path(), "short\n"), 0);
    assert_eq!(admin_password(d.path(), "a-long-enough-password\n"), 0);
}

#[cfg(unix)]
#[test]
fn it_stops_within_five_seconds_of_sigterm() {
    let d = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut c = bin(d.path())
        .env("WITTYRELAY_HTTP", format!("127.0.0.1:{port}"))
        .env("WITTYRELAY_LISTEN", "/ip4/127.0.0.1/tcp/0")
        .env("WITTYRELAY_KEYS", "a-test-access-key-0123456789")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let t = Instant::now();
    loop {
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"GET /readyz HTTP/1.0\r\n\r\n");
            let mut r = String::new();
            let _ = std::io::Read::read_to_string(&mut s, &mut r);
            if r.starts_with("HTTP/1.1 200") || r.starts_with("HTTP/1.0 200") {
                break;
            }
        }
        assert!(t.elapsed() < Duration::from_secs(20), "never became ready");
        std::thread::sleep(Duration::from_millis(100));
    }
    let k = Command::new("kill")
        .args(["-TERM", &c.id().to_string()])
        .status()
        .unwrap();
    assert!(k.success());
    let t = Instant::now();
    let st = loop {
        if let Some(s) = c.try_wait().unwrap() {
            break s;
        }
        if t.elapsed() > Duration::from_secs(5) {
            let _ = c.kill();
            panic!("did not stop within 5 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(st.success(), "{st:?}");
}

/// Starts the relay with its admin page on and gives back the lines it writes, as they come.
fn start_with_admin(
    dir: &std::path::Path,
) -> (std::process::Child, std::sync::mpsc::Receiver<String>) {
    use std::io::BufRead;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut c = bin(dir)
        .env("WITTYRELAY_ADMIN", format!("127.0.0.1:{port}"))
        .env("WITTYRELAY_HTTP", "")
        .env("WITTYRELAY_LISTEN", "/ip4/127.0.0.1/tcp/0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = c.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    (c, rx)
}

/// REL-001: with no admin password yet, the log carries a setup token to type in, once; after
/// `admin-password` it does not.
#[test]
fn it_says_the_setup_token_until_a_password_is_set() {
    let line = |rx: &std::sync::mpsc::Receiver<String>, want: &str| -> Option<serde_json::Value> {
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(l) => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l)
                        && v["msg"].as_str().is_some_and(|m| m.contains(want))
                    {
                        return Some(v);
                    }
                }
                Err(_) => return None,
            }
        }
    };
    let d = tempfile::tempdir().unwrap();
    let (mut c, rx) = start_with_admin(d.path());
    let v = line(&rx, "no password yet");
    let _ = c.kill();
    let _ = c.wait();
    let v = v.expect("the relay never said its setup token");
    let token = v["setup token"].as_str().unwrap();
    assert!(token.len() >= 16 && !token.contains(' '), "{token}");
    assert_eq!(v["or"], "wittyrelay admin-password");
    // With a password set, there is nothing to type in.
    assert_eq!(admin_password(d.path(), "a-long-enough-password\n"), 0);
    let (mut c, rx) = start_with_admin(d.path());
    assert!(
        line(&rx, "admin page").is_some(),
        "the admin page was never reported"
    );
    let mut told = false;
    while let Ok(l) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
        told |= l.contains("setup token");
    }
    let _ = c.kill();
    let _ = c.wait();
    assert!(!told, "a setup token after a password was set");
}

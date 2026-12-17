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

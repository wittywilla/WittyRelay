// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! HTTP/1.1 for one request on one stream, as the server's helper takes it.

use std::io;

use futures::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// The most an answer's head may take.
const MOST_HEAD: usize = 64 * 1024;
const PIECE: usize = 64 * 1024;

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// How an answer's body ends.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Left {
    /// This much is still to come.
    Known(u64),
    /// In chunks: of the present one this much, and whether one came before it.
    Chunk(u64, bool),
    /// With the stream.
    Open,
    Done,
}

/// An answer. Its body is read as it comes.
pub struct Answer<S> {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    stream: S,
    buffer: Vec<u8>,
    left: Left,
}

fn clean(text: &str) -> bool {
    !text.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f)
}

/// The request's bytes. What could be read as another request is refused.
fn head(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<usize>,
) -> io::Result<Vec<u8>> {
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    if !token(method) || !path.starts_with('/') || path.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
        return Err(bad("not a request"));
    }
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: witty.p2p\r\n");
    for (name, value) in headers {
        if !token(name) || !clean(value) {
            return Err(bad("not a header"));
        }
        let own = [
            "host",
            "connection",
            "content-length",
            "transfer-encoding",
            "upgrade",
        ];
        if !own.contains(&name.to_ascii_lowercase().as_str()) {
            out += &format!("{name}: {value}\r\n");
        }
    }
    if let Some(n) = body {
        out += &format!("Content-Length: {n}\r\n");
    }
    out += "Connection: close\r\n\r\n";
    Ok(out.into_bytes())
}

/// Asks, and reads the head of the answer.
pub async fn ask<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
) -> io::Result<Answer<S>> {
    let mut out = head(method, path, headers, body.as_ref().map(Vec::len))?;
    out.extend(body.unwrap_or_default());
    let mut buffer = Vec::with_capacity(4096);
    let mut sent = 0;
    // A server may answer before it has read everything, and a large body needs its leave: both are done at once.
    let (status, got, end) = loop {
        let mut piece = [0; 4096];
        let n = futures::future::poll_fn(|cx| {
            use std::{pin::Pin, task::Poll};
            while sent < out.len() {
                match Pin::new(&mut stream).poll_write(cx, &out[sent..]) {
                    Poll::Ready(Ok(n)) => sent += n,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Pending => break,
                }
            }
            let _ = Pin::new(&mut stream).poll_flush(cx);
            Pin::new(&mut stream).poll_read(cx, &mut piece)
        })
        .await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer.extend_from_slice(&piece[..n]);
        let mut lines = [httparse::EMPTY_HEADER; 128];
        let mut answer = httparse::Response::new(&mut lines);
        match answer.parse(&buffer).map_err(|_| bad("not an answer"))? {
            httparse::Status::Complete(end) if answer.code == Some(100) => {
                buffer.drain(..end);
            }
            httparse::Status::Complete(end) => {
                let text = |h: &httparse::Header| {
                    (
                        h.name.to_ascii_lowercase(),
                        String::from_utf8_lossy(h.value).into_owned(),
                    )
                };
                break (
                    answer.code.unwrap_or(0),
                    answer.headers.iter().map(text).collect::<Vec<_>>(),
                    end,
                );
            }
            httparse::Status::Partial if buffer.len() > MOST_HEAD => {
                return Err(bad("too long a head"));
            }
            httparse::Status::Partial => {}
        }
    };
    buffer.drain(..end);
    let find = |name: &str| got.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    let left = if method == "HEAD" || matches!(status, 204 | 304) {
        Left::Done
    } else if find("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        Left::Chunk(0, false)
    } else if let Some(n) = find("content-length") {
        Left::Known(n.trim().parse().map_err(|_| bad("not a length"))?)
    } else {
        Left::Open
    };
    Ok(Answer {
        status,
        headers: got,
        stream,
        buffer,
        left,
    })
}

impl<S: AsyncRead + AsyncWrite + Unpin> Answer<S> {
    async fn more(&mut self) -> io::Result<bool> {
        let at = self.buffer.len();
        self.buffer.resize(at + PIECE, 0);
        let got = self.stream.read(&mut self.buffer[at..]).await;
        self.buffer.truncate(at + *got.as_ref().unwrap_or(&0));
        Ok(got? > 0)
    }

    async fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(at) = self.buffer.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buffer[..at]).into_owned();
                self.buffer.drain(..at + 2);
                return Ok(line);
            }
            if self.buffer.len() > MOST_HEAD || !self.more().await? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// The next piece of the body, or nothing at its end.
    pub async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        while let Left::Chunk(0, before) = self.left {
            if before {
                self.line().await?;
            }
            let line = self.line().await?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| bad("not a chunk"))?;
            if size == 0 {
                while !self.line().await?.is_empty() {}
                self.left = Left::Done;
            } else {
                self.left = Left::Chunk(size, true);
            }
        }
        let most = match self.left {
            Left::Done | Left::Known(0) => return Ok(None),
            Left::Known(n) | Left::Chunk(n, _) => n,
            Left::Open => u64::MAX,
        };
        if self.buffer.is_empty() && !self.more().await? {
            return if self.left == Left::Open {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let n = self
            .buffer
            .len()
            .min(usize::try_from(most).unwrap_or(usize::MAX));
        let rest = self.buffer.split_off(n);
        let piece = std::mem::replace(&mut self.buffer, rest);
        match &mut self.left {
            Left::Known(left) | Left::Chunk(left, _) => *left -= n as u64,
            _ => {}
        }
        Ok(Some(piece))
    }

    /// The person went elsewhere: the server learns it.
    pub async fn stop(mut self) {
        let _ = self.stream.close().await;
    }
}

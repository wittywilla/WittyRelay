// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Finds the public address of the computer the relay runs on. Most rented computers have it on a network card of
//! their own. Some are behind their provider's translation and can only ask the provider, on an address that leads
//! nowhere but to it. Nobody else on the internet is asked.

use std::net::IpAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::code::Place;
use crate::registry::is_public;

/// Where a rented computer asks its provider about itself.
const PROVIDER: &str = "169.254.169.254";
const WAIT: Duration = Duration::from_millis(1500);

async fn ask(method: &str, path: &str, header: &str) -> Option<String> {
    let talk = async {
        let mut s = TcpStream::connect((PROVIDER, 80)).await.ok()?;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {PROVIDER}\r\n{header}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        s.write_all(request.as_bytes()).await.ok()?;
        let mut answer = Vec::new();
        s.take(16 << 10).read_to_end(&mut answer).await.ok()?;
        let text = String::from_utf8(answer).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        head.split_whitespace()
            .nth(1)
            .filter(|code| *code == "200")?;
        Some(body.trim().to_owned())
    };
    tokio::time::timeout(WAIT, talk).await.ok()?
}

fn public(text: Option<String>) -> Option<IpAddr> {
    text?.trim().parse().ok().filter(|ip| is_public(*ip))
}

/// The address the provider says this computer has, in the three ways providers are asked.
async fn provider() -> Option<IpAddr> {
    let first = async {
        let token = ask(
            "PUT",
            "/latest/api/token",
            "X-aws-ec2-metadata-token-ttl-seconds: 60",
        )
        .await?;
        let sane = token.len() <= 200 && token.bytes().all(|b| b.is_ascii_graphic());
        let header = format!("X-aws-ec2-metadata-token: {}", sane.then_some(token)?);
        public(ask("GET", "/latest/meta-data/public-ipv4", &header).await)
    };
    let second = async {
        let path = "/computeMetadata/v1/instance/network-interfaces/0/access-configs/0/external-ip";
        public(ask("GET", path, "Metadata-Flavor: Google").await)
    };
    let third = async {
        let path = "/metadata/instance/network/interface/0/ipv4/ipAddress/0/publicIpAddress?api-version=2021-02-01&format=text";
        public(ask("GET", path, "Metadata: true").await)
    };
    let (a, b, c) = tokio::join!(first, second, third);
    a.or(b).or(c)
}

/// The places to put in a relay code: what the owner said, else this computer's own public addresses (`own`), else
/// what its provider says. Empty when it has none that is known.
pub async fn places(said: &[String], own: &[IpAddr]) -> Vec<Place> {
    let said: Vec<Place> = said.iter().filter_map(|a| Place::read(a)).collect();
    if !said.is_empty() {
        return said;
    }
    let mut found: Vec<IpAddr> = Vec::new();
    for ip in own.iter().filter(|ip| is_public(**ip)) {
        // One of each family: a computer has many IPv6 addresses, and most of them don't last.
        if !found.iter().any(|f| f.is_ipv4() == ip.is_ipv4()) {
            found.push(*ip);
        }
    }
    if !found.iter().any(IpAddr::is_ipv4)
        && let Some(ip) = provider().await
    {
        found.push(ip);
    }
    found.sort_by_key(IpAddr::is_ipv6);
    found.into_iter().map(Place::Ip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_the_owner_said_comes_first_then_one_of_each_family() {
        let own: Vec<IpAddr> = ["10.0.0.2", "2600::1", "2600::2", "8.8.4.4"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(
            places(&["relay.example.com".into()], &own).await,
            [Place::Name("relay.example.com".into())]
        );
        assert_eq!(
            places(&[], &own).await,
            [
                Place::Ip("8.8.4.4".parse().unwrap()),
                Place::Ip("2600::1".parse().unwrap())
            ]
        );
    }
}

# WittyRelay

An optional relay for WittyMediaServer: a small program on the internet that passes a connection between an app and its server when the two can't reach each other directly. It can't read what it carries, because everything is encrypted between the app and the server. Its admin page is described in [docs/ADMIN.md](docs/ADMIN.md).

## Run your own

1. On a computer the internet can reach, open UDP and TCP port 4001.
2. Set your public address: `export WITTYRELAY_ANNOUNCE=/ip4/203.0.113.5/udp/4001/quic-v1,/ip4/203.0.113.5/tcp/4001`
   (add the same two with `/ip6/...` if it has IPv6, or use `/dns/your.name/...`).
3. Docker: `docker compose up -d`, then `docker compose logs wittyrelay`.
   Without Docker: `cargo build --release && ./target/release/wittyrelay`.
4. The log shows the relay's address, and on the first start its access key.
5. In WittyMediaServer: Settings → Remote access → Private connections → Your own WittyRelay: paste both.
6. Limits are safe to start with (8 Mbit/s a connection, 32 servers); change them on the [admin page](docs/ADMIN.md).

## Licence

GNU Affero General Public License, version 3 or later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

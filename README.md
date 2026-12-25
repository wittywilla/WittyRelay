# WittyRelay

An optional relay for WittyMediaServer: a small program on the internet that passes a connection between an app and its server when the two can't reach each other directly. It can't read what it carries, because everything is encrypted between the app and the server. Its admin page is described in [docs/ADMIN.md](docs/ADMIN.md).

## Run your own

You need a computer that the internet can reach: the smallest rented one will do.

1. Paste this into it (Linux with systemd or OpenRC, or macOS):

   ```sh
   curl -fsSL https://raw.githubusercontent.com/wittywilla/WittyRelay/main/install.sh | sudo sh
   ```

   It asks nothing, starts with the computer, and shows a **relay code** as text and as a QR code.
2. In WittyMediaServer: Settings, Away from home, **Add a relay**. Paste the code or scan it. The server tries the relay and says whether it works.

If your provider has a firewall of its own, let TCP and UDP 443 in there. The same line again updates the relay and keeps its codes; `| sudo sh -s -- --remove` takes it away, except for the opening in this computer's firewall. Which computer to choose, and what to do when it doesn't work: [docs/HOSTING.md](docs/HOSTING.md).

### Codes

A code says where the relay is and lets servers use it, so give it only to people you know. Nobody uses the relay without one.

| Command | What it does |
|---|---|
| `sudo wittyrelay code` | Shows the code again |
| `sudo wittyrelay code new "Name" 2` | Makes another one, here for up to 2 servers |
| `sudo wittyrelay codes` | Lists them, with how many servers use each |
| `sudo wittyrelay take-back ID` | Takes one back: its servers are cut off at once |
| `sudo wittyrelay status` | Where it runs and for how many |

### Good to know

- One port does it all: 443, UDP for speed and TCP with TLS for networks that let nothing else out. If something else on the computer has 443 already, the relay takes 4001 and says so; hotels and offices may then block it.
- It finds its public address by itself. If it can't, put it at the end of the line: `| sudo sh -s -- 203.0.113.5`.
- Docker works too: `docker compose up -d`, then `docker compose exec wittyrelay wittyrelay code`.
- To build it yourself: `cargo build --release`, then `sudo sh install.sh --file target/release/wittyrelay`.
- Limits are safe to start with (8 Mbit/s a connection, 32 servers); change them on the [admin page](docs/ADMIN.md).
- It can be opened to everybody, with an amount a month for each server and for the whole relay: [docs/PUBLIC.md](docs/PUBLIC.md).
- `testbed/run` tries connections over simulated networks of every kind, on Linux.

## Licence

GNU Affero General Public License, version 3 or later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

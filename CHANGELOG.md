# Changelog

## Unreleased

### New

- **Browsers can come in too**, on the same UDP port and without a certificate from anybody: a web page reaches a server
  through the relay, and straight wherever the routers allow it. A relay for everybody only introduces pages to servers
  and passes nothing else on. A page opens files, links and QR codes. The page's half is `browser/`, described in [docs/BROWSER.md](docs/BROWSER.md).
- **`.wittyrelay` files**, in `file/` and described in `docs/FILE.md`: an invitation or a relay code to send or to put on a USB stick, signed by the server it is for and locked with a password.
- **One code instead of an address and a key.** `wittyrelay code` shows a text and a QR with all a server needs. Each code is its own: it has a name, lets in as many servers as you say, and can be taken back at once.
- **One line installs it** on a Linux computer with systemd: `install.sh` puts the program in its place, starts it with the computer, opens the port in this computer's firewall and shows the code. `--remove` takes all of it away again.
- **A server knows whether it can be reached from outside**, also when this is the only relay it uses: the relay calls it
  back when asked, and only at the address the server itself is connected from.
- **One port, 443, for everything:** UDP for speed, and TCP that is TLS from its first byte for hotels, offices and schools that let nothing else out.
- **Films keep their speed on lines that lose packets**, such as Wi-Fi and mobile networks, and a connection goes on when the server's address changes. The QUIC transport is ours for that: `quic/`.
- **Of several connections, the best is used:** straight over UDP before TCP, and either before the relay. libp2p takes any
  of them, and a film could crawl beside a better one. Many streams are asked for at once, too: `stream/`.
- **A film goes on when the straight way takes the relay's place.** In a browser, what was still loading through the
  relay could wait for ever; now it ends at once and is asked for again on the better connection.
- **Browsers find a relay at any of its addresses**, not only the first one it names, which may be of a kind their
  network hasn't got.
- **The testbed opens the real page in real browsers**, Chromium and Firefox, in eight of its networks: `docs/BROWSER.md`.
- **After a restart, servers and devices know at once** that their old connections are gone.
- **`testbed/run`** tries the real programs over 34 simulated networks and says what connects.
- **Easier to run your own.** `docker compose up` builds and starts it, the plain program keeps its data in your own folder, and an access key is made on the first start when none is named.
- **The log no longer holds anyone's address.**
- **Sign-in and first-run are one centred card** with the relay's mark and name (the name you gave it, if any), its messages and the version inside it.
- **No idle wakeups.** The two 5-second timers are gone: the sampler runs only while a circuit is open and registrations are dropped at their own deadline. `wittyrelay_timer_wakeups_total` counts wakeups and is 0 while idle.
- **Limits apply at once, to new circuits.** Saving the settings page, or SIGHUP, changes speeds, caps, durations, allowances and access lists in the running relay; open circuits keep theirs.
- **Use per server, and Stop serving.** The status page shows circuits and bytes for each server and can stop and resume serving one; the list survives a restart.

- **A busy answer says when to come back** (#15): `retryAfterSec` in the registration answer, the time until
  that address's or server's oldest registration leaves the one-minute window. Servers from 0.9.0-alpha wait that
  long rather than a fixed minute; older servers ignore it. The default per-server allowance stays at 10 a minute:
  the per-address one binds first, and 0.9.0 servers send an unchanged device list only at the 5-minute renewal.

### Fixed

- **The programs name no folder of the computer that built them.** `scripts/build.sh` builds them, and `scripts/no-paths.sh` looks.
- **`wittyrelay code` right after the relay started** waits until the relay knows its address. It often said that the address isn't known.
- **The admin page and the log name the server's page as it is from WittyMediaServer 0.9.0** (#21): Settings →
  Remote access → Advanced and other ways in → Private connections → Your own WittyRelay. The version is 0.3.0.
- **Admin page: a link to part of a page lands below the top bar** (#13). Skip to content, and the sections on
  Status, Health and Settings, used to land under the sticky bar. The e2e test checks every page at a computer's
  and a phone's width: nothing under the bar, the title in line with the page, and no heading said twice.
- **Signing in and first run are one card** with the relay's name on it, centred both ways, with no bar above it and
  nothing to scroll at 720 pixels tall, as WittyMediaServer's own sign-in pages are. The e2e test checks both.

## 0.2.0

### New

- **An admin page** for whoever runs a relay ([docs/ADMIN.md](docs/ADMIN.md)). Off unless `WITTYRELAY_ADMIN` is set; the Compose file turns it on at `http://localhost:8081`, kept to the machine itself.
  - **Status:** up or not, version, uptime, servers registered, device connections open and a minute, bandwidth now and at its peak, a ten-minute graph, and refusals by reason. Counts only, and short IDs that are new every run: never who uses the relay or what it carries.
  - **Health:** checks, the public addresses and ports, and the last 50 warnings and errors with nothing but their message.
  - **Settings:** bandwidth caps, connection and per-address limits, the name and note, and the log level, saved to the configuration file (`wittyrelay.json` in the data volume when there is no other). Settings set in the environment show read-only. Limits apply at the next restart, the log level at once.
  - **Connect a server:** ports to open, keys, where to paste the address on a WittyMediaServer, and a `docker-compose.yml`.
  - The first password is set with a one-time setup token from the log, or with `wittyrelay admin-password`. It's kept as an argon2id hash. Sign-in is rate-limited; sessions are `Secure`, `HttpOnly`, `SameSite=Strict` cookies; every form has a CSRF token; the Content-Security-Policy allows only the page's own embedded files.
  - Light and dark, following the device, in WittyMediaServer's colours; fits a phone; labelled for screen readers and usable from the keyboard.
- **Relay health, told to servers.** The offer now carries `health`: `state` (`ok`, `busy`, `full` or `starting`) and `load`, the fullest of servers, device connections, all connections and bandwidth, rounded to 10%. It comes with relay-info, every registration and `/info`, so a server's remote access screen can show how its relay is doing. Coarse on purpose: anyone who reaches the relay may ask. `/metrics` adds `wittyrelay_load_percent`, `wittyrelay_connections` and `wittyrelay_bandwidth_bits`.
- **Status shows live connections and the per-network limits:** what servers are told about health; every connection open (in, out, and still saying who they are) against the relay's budget, and memory in use; and for each per-network limit, what it allows, the busiest network or address now, and how many are at the limit. Counted from addresses held in memory only: the page and the log get numbers.
- `wittyrelay admin-password` sets the admin page's password from standard input.
- The configuration file can also be `wittyrelay.json` in the data directory.

### Changed

- A `logLevel` that isn't `debug`, `info`, `warn` or `error` now stops the relay at start, with the reason, instead of being taken as `info`.

### Tests

- Every admin endpoint's sign-in and CSRF rules, sessions, rate limits, settings, and that no page shows a key, token or address (`go test -race`).
- The page in a real browser (Playwright, `e2e/`): first run, every page, settings, sign-out and in, the keyboard, a phone's width, dark mode, and no CSP violations.
- The image run as the Compose file runs it (read-only, no capabilities, user 65532), from the setup token to a setting that outlives a restart (`scripts/docker-admin-check.sh`).

## 0.1.0

- The first WittyRelay: libp2p's circuit relay v2 with registration, access keys, limits told before use, and speed limits, in a distroless image for amd64 and arm64.

# Hosting your own relay

Most homes don't need one: apps and servers usually find a direct way. A relay helps where a router or an internet provider
blocks that, and in hotels and offices that let almost nothing out.

## Two ways to have one

| | A friend's WittyMediaServer | A computer of your own on the internet |
|---|---|---|
| What it takes | Nothing to install: they press **Settings, Relay, Make a code** | A small rented computer, or one with a public address |
| Costs | Nothing | The rent, and perhaps the data |
| Works in hotels and offices | Often not: those may let only port 443 out | Yes, on port 443 |
| It has to be | Reachable from outside. Their Relay page says whether it is | On, day and night |

The rest of this page is about the second.

## Which computer

- **Any small one.** The relay needs little memory (it holds itself under 192 MB in Docker) and hardly any disk.
- **With a public IPv4 address of its own.** An IPv6 address besides is good; on its own it leaves out many networks.
- **Near your home**, or between your home and where you usually are. Everything passes through it, so distance is felt.
- **Look at the data it includes.** A relay takes in and sends out all it carries. A film at 4 Mbit/s is about 1.8 GB an
  hour in, and the same again out.
- Linux with systemd or OpenRC, or macOS. With Docker, any Linux.

A computer at home behind the router you want to get around can't be the relay.

## Setting it up

1. Rent the computer and sign in to it, as its provider describes.
2. If the provider has a firewall of its own, let **TCP and UDP 443** in there. The installer opens the computer's own
   firewall, but can't reach that one. This is the step most often missed.
3. Install it. Until the first version is published, that is Docker:

   ```sh
   git clone -b testing https://github.com/wittywilla/WittyRelay && cd WittyRelay
   docker compose up -d
   docker compose exec wittyrelay wittyrelay code
   ```

   From the first version on, one line does it, without Docker:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/wittywilla/WittyRelay/main/install.sh | sudo sh
   ```
4. In WittyMediaServer: **Settings, Away from home, Add a relay**. Paste the code. The server tries it and says whether it
   works.

Give the code only to people you know: whoever has it can use your relay.

## When it doesn't work

With Docker, put `docker compose exec` in the commands: `docker compose exec wittyrelay wittyrelay status`.

| What you see | What to do |
|---|---|
| The server says the relay couldn't be reached | Nearly always the provider's firewall: TCP and UDP 443. Then see that the relay runs: `sudo wittyrelay status` |
| `status` shows no address, or a wrong one | Say it yourself: put it at the end of the install line, `sudo sh -s -- 203.0.113.5`. In Docker, set `WITTYRELAY_ADDRESS` |
| `status` shows port 4001 | Something else has 443, usually a web site. Open 4001 instead; hotels and offices may block it. A computer without a web site is better |
| It works at home and on mobile data, but not in a hotel | The hotel lets only 443 out. See the row above |
| Films stutter | The slowest of three lines sets the pace: your home's upload, the relay's, and where you are. The limits on the relay's [admin page](ADMIN.md) count too |
| It worked, then stopped | The computer has a new address, or is off. Make a new code and add it again |

## What it knows

It can't read what passes: that is encrypted between the app and the server. It does see the internet addresses of both, when
they are connected, and how much passes. It keeps no list of addresses in its log.

## Looking after it

- **Updating:** the install line again. It keeps the codes. In Docker: `git pull && docker compose up -d --build`.
- **Moving to another computer:** install it there, and add its new code. The old code belongs to the old relay.
- **Someone shouldn't use it any more:** `sudo wittyrelay codes`, then `sudo wittyrelay take-back ID`.
- **Taking it away:** the install line with `| sudo sh -s -- --remove`. The opening in the computer's firewall stays, in case
  something else uses it.
- To open a relay to everybody, read [PUBLIC.md](PUBLIC.md) first: you are responsible for it.

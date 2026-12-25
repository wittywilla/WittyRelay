# A relay for everybody

Normally a WittyRelay lets in only servers that have one of its codes. Opened to everybody, it takes any WittyMediaServer, with no account and no code, and holds itself to amounts instead, so it can't run up a bill by itself.

Whoever runs one is responsible for it: for what it costs, for answering people who write, and for the rules and privacy text it needs where they live. WittyMediaServer runs none itself.

## Opening one

On a rented computer with a public address:

```bash
curl -fsSL https://raw.githubusercontent.com/wittywilla/WittyRelay/main/install.sh | sudo sh -s -- --public
```

It asks for a name, where people can write to you, this computer's address (it usually finds that by itself), and a password for your own page. On a relay that runs already, `sudo wittyrelay public` asks the same.

TCP and UDP 443 must be open to the internet, and TCP 80 for the page everybody may see.

## Your page

It is reachable only from the relay's own computer. From yours:

```bash
ssh -L 8081:127.0.0.1:8081 root@relay.example.com
```

then open `http://localhost:8081/public`. It shows who uses the relay (by key), how much, what the month will cost by its end from the prices you enter, and what needs your attention. It has a switch to take no new servers, one that stops everything at once, a message to everybody, and the list of blocked keys and addresses.

The same from the command line:

| Command | What it does |
|---|---|
| `wittyrelay public` | How it is, what needs attention, its public code |
| `wittyrelay public close` / `open` | Take no new servers, or take them again |
| `wittyrelay public stop` / `start` | Cut everybody off at once, or serve them again |
| `wittyrelay public say <words>` | A message every server shows its owner |
| `wittyrelay public block <ID or address>` / `unblock` | Keep someone out |
| `wittyrelay public off` | A private relay again |

## What it holds itself to

| | At first | |
|---|---|---|
| Each server, a month | 10 GB | At full speed. After that it is slowed to 500 kbit/s, never cut off. |
| All servers behind one address | three times that | |
| The whole relay, a month | 900 GB | After that it only introduces devices to servers, which costs next to nothing. |
| One connection | 4 Mbit/s, 4 GB, 3 hours | |
| Servers | 2,000 | |

Servers you gave a relay code are your guests: none of the monthly amounts are for them.

A server the relay doesn't know has to solve a small puzzle first, about a second of work. For one server that is nothing; for someone who wants to come as ten thousand it is a lot.

It is not a general proxy. A place is given only to a server that registered, a device gets through only to a server that listed it, and both ends speak WittyMediaServer's own encrypted protocol.

## What it keeps

- `month.json`: how much each server and address passed on this month, under names made with a random value that is thrown away when the month ends. Nobody can be followed from one month to the next.
- `blocked.json`: the keys and addresses you blocked.
- `public.json`: what you entered.

The log names no servers and no addresses. What passes through is encrypted between a person's devices and their server; the relay can't read it.

## Several relays

People's servers measure which relay is nearest and use that one, with the next as a spare. Update them one after another, from your own computer:

```bash
sh update-all.sh root@relay1.example.com root@relay2.example.com
```

It stops if one doesn't come back, so never more than one is away.

## A list of public relays

WittyMediaServer can offer relays from a list that whoever keeps it has signed:

```bash
wittyrelay list-key list.key
```

makes the signing key and prints its public half. Keep the key off the internet. Then

```bash
wittyrelay list-sign list.key relays.json 60 > public-relays.txt
```

signs a list for 60 days. `relays.json` holds the relays:

```json
[
  {
    "code": "wittyrelay:…",
    "name": "Example relay",
    "region": "Frankfurt",
    "contact": "relay@example.com",
    "rules": "https://example.com/rules",
    "privacy": "https://example.com/privacy"
  }
]
```

`code` is the public code the relay shows. A private relay's code is refused.

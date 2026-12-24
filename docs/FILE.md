# The .wittyrelay file

A file that lets somebody in: a device to a WittyMediaServer (`invite`), or a server to a relay (`relay`). It can be sent, kept on a USB stick, or opened from the share menu. The crate [`file/`](../file) reads and writes it; this page is for whoever wants to do so with other software.

Ending `.wittyrelay`, media type `application/vnd.wittyrelay`, at most 128 KiB. Numbers are big-endian.

## What it is worth

Whoever has the file (and its password) can ask to be let in, within its limits. It holds no password of an account, no lasting access and no private key, and says nothing about what is in the library. The signature shows that the file is as it was made. It does **not** show that its maker is who they say: an app shows whose server it is, says so when it hasn't met that server before, and contacts nothing before the person agrees.

## The bytes

| Bytes | What |
|---|---|
| 8 | `89 57 52 45 4C 41 59 0A` (`\x89WRELAY\n`) |
| 1 | Version: 1 |
| 1 | 0: open. 1: locked with a password |
| 46 | Only when locked: Argon2id's memory in KiB (4 bytes, always 65536), passes (1, always 3), lanes (1, always 1), salt (16), nonce (24) |
| rest | The body; when locked, sealed with XChaCha20-Poly1305 with everything before it as associated data |

The key is the 32 bytes that Argon2id (version 0x13) makes of the password and the salt. A reader takes only the values above, before it sets memory aside: others belong to a later version.

The body: the length of the contents (4 bytes), the contents (JSON, UTF-8), a signature (64 bytes), and zeros up to a multiple of 1024 bytes. The signature is Ed25519 over `wittyrelay file 1\n` and the contents as they stand, by the key in `server.id`.

A reader refuses a body whose length is no multiple of 1024, filling that isn't zero, a field that is there twice, and a locked file whose contents don't say `protected`.

### The password as text

NFKC. Any row of spaces and dashes becomes one space, and spaces around it go. Control characters, characters Unicode hasn't given out, and more than 256 characters are refused. Four or more words of plain letters are taken in small letters.

## The contents

| Field | What |
|---|---|
| `kind` | `invite` or `relay` |
| `server` | `id` (its libp2p ID, made from an Ed25519 key), `name`, and where there is one `color` (`#rrggbb`) and `picture` (JPEG, PNG or WebP, base64, at most 32 KiB) |
| `addrs` | Up to 16 libp2p addresses, the best first; ways through a relay name the relay |
| `invite` | For `invite`: `secret` (16 to 64 letters, digits, `-` and `_`), `until` (Unix seconds), `uses`, `asks` (an administrator says yes first), `profile`, `administrator` |
| `relay` | For `relay`: the relay's code, `wittyrelay:…` |
| `from`, `made` | Who made it, as they chose to be called, and when (Unix seconds) |
| `protected` | It was made with a password |
| `must` | Names of fields a reader has to keep to. One that doesn't know them all stops, and says that the app needs an update |

Fields a reader doesn't know are left aside.

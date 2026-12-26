# From a web page to a server at home

A web page can reach a WittyMediaServer without any other computer than the ones the person has: their own relay, or a
relay for everybody, and the server. `browser/` is the page's half, `web-transport/` the answering end, which every relay
and server has on the UDP port it uses anyway.

## How it works

1. The page reads a `.wittyrelay` file by itself (`read_file`). It says who the server is, by its key, and where it can be
   found. Nothing is sent anywhere for that.
2. It connects with WebRTC Direct, as libp2p describes it: the address holds the hash of the other end's certificate, and
   a Noise handshake inside proves both keys. The certificate is made from the node's key and never changes, so an address
   stays valid.
   One thing differs from that description: the browser's own ICE name is left as it is, because browsers are about to
   forbid changing it. The page makes a random name for the other end, which is what the checks carry.
3. Through a relay the connection to the server is encrypted end to end once more, as for the apps.
4. Then it looks for a straight way (`meet`): the relay tells the page from which address it is seen, the page tells the
   server, and the server opens its router for it. The relay isn't needed any more after that.
5. HTTP goes over streams of `/wittymedia/web/1.0.0`, one request on each. A data channel has no way to tell its sender to
   wait, so `flow/` adds it.

A relay for everybody passes on at most 32 KiB for a page, in a minute, and only so many times an hour: enough to
introduce it. Where no straight way exists the page is told so.

## Building it

    rustup target add wasm32-unknown-unknown
    cargo install wasm-bindgen-cli --version <the one in browser/Cargo.lock>
    browser/build.sh <folder>

It is about 0.6 MB compressed. All it needs of the page's content policy is `'wasm-unsafe-eval'`.

## Using it

```js
import init, { Way, read_file, enrol } from './wittyrelay_browser.js'
await init()
let read = JSON.parse(read_file(bytes, undefined))     // {locked: true}: ask for the password. {bad: …}: why not
read = JSON.parse(read_file(bytes, password))          // {contents: {server: {id, name, …}, addrs, invite, from, …}}
const { server, addrs, invite } = read.contents
const answer = JSON.parse(await enrol(server.id, addrs, invite.secret, 'Firefox on Linux', seed))
                                                       // {ok, reason, number, code, serverName}. seed: 32 bytes, the device
const way = new Way(seed)
let how = await way.connect(server.id, addrs)          // 'direct', 'relayed' or 'introduced'
if (how !== 'direct') await way.meet(server.id, addrs) // rejects when there is no straight way. 'relayed' goes on working
const a = await way.ask(server.id, 'GET', '/api/v2/…', ['range', 'bytes=0-'], undefined)
a.status; a.headers                                    // names and values in turn
for (let piece; (piece = await a.next()); ) …          // await a.stop() when nobody wants the rest
```

- `read_link(text)` reads an invitation link or the text of a QR code, with the same answer as `read_file`:
  `wittymedia://p2p/…`, or any address that ends in `#p2p/…`, a part browsers never send to the host. `NotForBrowsers` means
  that the link names no way a browser could take.
- `read_file` with a password takes 64 MiB and a moment: call it in a worker.
- `way.way(id)` says how the server is reached now, and nothing once the connection is gone. Then `connect` again.
- While it changes from the relay to a straight way, new requests wait for a moment, and one that takes longer than two
  seconds breaks off: ask again from where it stopped.
- `way.whereabouts(id)` gives the addresses to keep for the next time.
- Browsers without WebRTC, and networks that let no UDP out, can't do any of this.

`testbed/web/try.py` does all of it with a real browser between two simulated routers.

`testbed/run` also presses through WittyMediaServer's real Connect page in Chromium and Firefox, over eight simulated
networks, when it is told where the page is (`npm run build:connect` in its `web/`) and which Node runs the script:
`PLAYWRIGHT=<folder with playwright> testbed/run page=<web/dist-connect> node=$(which node) page:`. It opens a locked file,
waits for the server's yes, loads a film, comes back from the page's own list, and comes in with a link.

`testbed/web/safari.sh <folder>` tries the browser's half in a Mac's own WebKit, the engine Safari has, against an answering
end on the same computer (`examples/webend.rs`). It needs no server and nothing leaves the computer. It shows that WebKit
connects, reads large answers and stops them; it doesn't show routers, relays or an iPhone.

# Streams over the best connection

This is `libp2p-stream` 0.5.0-alpha from [rust-libp2p](https://github.com/libp2p/rust-libp2p) (MIT, copyright Protocol
Labs and the rust-libp2p contributors). It speaks with every libp2p node.

Changed:

- **Which connection.** Two computers often have several: over a relay, over TCP and over QUIC. The original takes any of
  them for each stream, so that a film ran over the relay or crawled over TCP while a better connection stood beside it.
  Here a stream takes the best: straight over UDP, then straight over TCP, then through a relay, and of two alike the
  newer.
- **Many at once.** The original lets a stream wait until the one asked for before it is there, a round trip each. A
  page with forty pictures waited four seconds on a line of 100 ms. Here up to a hundred are asked for at once.
- **None lost.** When several streams come in at the same moment, the original drops those that aren't fetched at once.
- **None left waiting.** A stream ends with its connection, whichever side closes that. yamux 0.14 says nothing to its
  streams when this side does, and a film that was loading through a relay waited for ever once a better connection
  took the relay's place. `libp2p_stream::Stream` is what `open_stream` and `accept` give.
- **None kept.** What belongs to a closed connection is forgotten.
- **Through a relay on purpose.** `Control::prefer_relay` sends a peer's new streams through a relay although there is a
  straight connection, for when that is slower. `IncomingStreams::next_with_way` says which way a stream came.

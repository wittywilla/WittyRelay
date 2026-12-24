# QUIC for lines that lose packets

This is `libp2p-quic` 0.14.0 from [rust-libp2p](https://github.com/libp2p/rust-libp2p) (MIT, copyright 2017-2020 Parity
Technologies (UK) Ltd. and the rust-libp2p contributors; each file carries its notice). The protocol on the wire is
unchanged and it speaks with every libp2p node.

Changed: how fast a connection sends. The original takes every lost packet as a sign that the line is full and slows
down for long; on Wi-Fi, mobile networks and behind home routers that made films stop on lines with plenty of room.
See `src/config.rs`. Take over a new release of the original by copying its `src` and making that change again; when it
lets the congestion control be chosen, this folder can go.

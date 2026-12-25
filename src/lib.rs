// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyRelay: a relay for WittyMediaServer's peer-to-peer connections, for the
//! times a device and its server can't connect directly.
//!
//! It is libp2p's circuit relay v2, which WittyMediaServer and its apps already
//! speak. What it adds is what a relay run for other people needs: servers
//! register before they hold a place, each server says which devices may reach
//! it through the relay, every limit is said before use, and speed is limited
//! per connection and in all. What it carries is encrypted end to end between
//! the device and the server: the relay can't read the media.
//!
//! The library without the `web` feature is the relay alone: a program that
//! embeds it gives it a configuration, a data folder, a key and a logger.

#[cfg(feature = "web")]
pub mod admin;
pub mod circuit;
pub mod code;
pub mod codes;
pub mod config;
#[cfg(feature = "web")]
pub mod control;
pub mod desk;
pub mod dialback;
pub mod guard;
pub mod health;
#[cfg(feature = "web")]
pub mod http;
#[cfg(feature = "web")]
pub mod httpd;
pub mod logring;
pub mod metrics;
pub mod protocol;
pub mod public;
pub mod puzzle;
pub mod registry;
pub mod service;
pub mod settings;
pub mod snapshot;
/// QUIC as relays, servers and devices all speak it.
pub mod quic {
    use libp2p::core::muxing::StreamMuxerBox;
    use libp2p::core::transport::Boxed;
    use libp2p::identity::Keypair;
    use libp2p::{PeerId, Transport};
    pub use wittyrelay_quic::*;

    /// The transport, for a node with this key. Its ports are shared with [`crate::web`], where that is given.
    pub fn transport(
        key: &Keypair,
        share: Option<crate::web::Share>,
    ) -> Boxed<(PeerId, StreamMuxerBox)> {
        let config = Config::new(key);
        let config = match share {
            Some(s) => config.share_port(s),
            None => config,
        };
        tokio::Transport::new(config)
            .map(|(peer, connection), _| (peer, StreamMuxerBox::new(connection)))
            .boxed()
    }
}

/// Connections from browsers, on the same port as QUIC.
pub mod web {
    use futures::channel::mpsc;
    use libp2p::core::muxing::StreamMuxerBox;
    use libp2p::core::transport::Boxed;
    use libp2p::identity::Keypair;
    use libp2p::{PeerId, Transport as _};
    pub use wittyrelay_web::*;

    /// What a QUIC transport shares its ports through.
    pub type Share = mpsc::UnboundedSender<wittyrelay_quic::shared::Shared>;

    /// The transport, what QUIC is given to share its ports with it, and what opens this computer's router.
    pub fn transport(
        key: &Keypair,
    ) -> Result<(Boxed<(PeerId, StreamMuxerBox)>, Share, Opener), String> {
        let (share, shares) = mpsc::unbounded();
        let web = Transport::new(key, shares)?;
        let opener = web.opener();
        let web = web
            .map(|(peer, connection), _| (peer, StreamMuxerBox::new(connection)))
            .boxed();
        Ok((web, share, opener))
    }
}
/// Streams whose reader sets the pace, as browsers need them.
pub use wittyrelay_flow as flow;
#[cfg(feature = "web")]
pub mod state;
pub mod tls;
pub mod util;
pub mod whereami;

/// Set at build time (WITTYRELAY_VERSION), else the package's version.
pub const VERSION: &str = match option_env!("WITTYRELAY_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

/// What other nodes are told this is.
pub const USER_AGENT: &str = "wittyrelay/1";

//! Play-on targets: UPnP/DLNA renderers, Sonos, Chromecast and Kodi.
//!
//! This crate lets the player send music to network devices, independent of any UI:
//!
//! - [`discovery`] finds targets via SSDP (UPnP media renderers, Sonos) and mDNS
//!   (Chromecast, Kodi) and keeps a live list; [`connect`] turns a [`Target`] into a
//!   [`Renderer`].
//! - [`server::MediaServer`] exposes local tracks and artwork over HTTP with Range and
//!   DLNA support, transcoding through `ffmpeg` when a renderer lacks a codec.
//! - [`Renderer`] is the unified control surface (load, gapless next, transport, volume,
//!   status), implemented by [`upnp::UpnpRenderer`], [`sonos::SonosRenderer`],
//!   [`chromecast::ChromecastRenderer`] and [`kodi::KodiRenderer`].
//! - [`RendererSession`] polls a renderer and reports [`SessionEvent`]s.
//!
//! Everything is blocking and thread-based; no async runtime is required. Event channels
//! are `async_channel` receivers, usable from blocking code (`recv_blocking`) or any
//! executor.

// Rust guideline compliant 2026-10-09

pub mod chromecast;
pub mod description;
pub mod didl;
pub mod discovery;
pub mod error;
mod http;
pub mod kodi;
pub mod net;
pub mod renderer;
pub mod server;
pub mod session;
pub mod soap;
pub mod sonos;
pub mod ssdp;
pub mod upnp;
mod xml;

#[doc(inline)]
pub use discovery::{
    ConnectOptions, Discovery, DiscoveryConfig, DiscoveryEvent, Endpoint, Target, connect,
};
#[doc(inline)]
pub use error::{Error, Result};
#[doc(inline)]
pub use renderer::{Capabilities, CastMedia, CastStatus, PlaybackState, Renderer, RendererKind};
#[doc(inline)]
pub use server::{MediaServer, ServerConfig, Token, Transcode};
#[doc(inline)]
pub use session::{RendererSession, SessionEvent};

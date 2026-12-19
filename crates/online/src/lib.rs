//! Online services: scrobbling, artist information, lyrics and radio directories.
//!
//! Everything here is blocking and runs on the caller's thread, except the [`Scrobbler`],
//! which owns a worker thread. Callers that must not block (a UI thread) run lookups on a
//! background executor or thread. No async runtime is needed.
//!
//! Requests carry the anonymous [`USER_AGENT`] and nothing about the user beyond what a call
//! needs. API keys (Last.fm) and tokens (ListenBrainz) come from the caller's configuration;
//! none are built in. Every client accepts other base URLs, for compatible servers and tests.
//!
//! - [`lastfm`] and [`listenbrainz`]: the two scrobbling services and their metadata.
//! - [`scrobble`]: when a play counts, the offline queue and the background [`Scrobbler`].
//! - [`metadata`]: artist biographies, pictures and album covers from MusicBrainz,
//!   Wikidata, Wikipedia, Deezer and the Cover Art Archive.
//! - [`lyrics`]: LRCLIB lookups and an LRC parser.
//! - [`radio`]: the Radio Browser directory and playlist (`.pls`, `.m3u`, `.xspf`)
//!   resolution.
//! - [`similar`]: mapping similar (artist, title) pairs onto local tracks.
//! - [`DiskCache`]: a file cache with expiry for any of the above.

// Rust guideline compliant 2026-10-09

mod cache;
mod error;
mod http;
mod json;
pub mod lastfm;
pub mod listenbrainz;
pub mod lyrics;
pub mod metadata;
pub mod radio;
mod ratelimit;
pub mod scrobble;
pub mod similar;
#[cfg(test)]
mod test_support;

#[doc(inline)]
pub use cache::DiskCache;
#[doc(inline)]
pub use error::Error;
#[doc(inline)]
pub use http::{Http, USER_AGENT};
#[doc(inline)]
pub use ratelimit::RateLimiter;
#[doc(inline)]
pub use scrobble::{Scrobble, Scrobbler, TrackMeta};

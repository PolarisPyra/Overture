//! The unified renderer abstraction used by the playback integration.
//!
//! Every backend (UPnP/DLNA, Sonos, Chromecast, Kodi) implements [`Renderer`]. All methods
//! are blocking network calls and take `&self`, so a renderer can be shared behind an
//! `Arc` between the UI thread and a [`RendererSession`](crate::RendererSession) poller.
//! Call them from a worker thread, never from the UI thread directly.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::time::Duration;

use crate::error::Result;

/// The protocol family of a renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RendererKind {
    /// A generic UPnP AV / DLNA MediaRenderer.
    Upnp,
    /// A Sonos speaker or group (UPnP plus Sonos extensions).
    Sonos,
    /// A Google Cast device.
    Chromecast,
    /// A Kodi media center reached over JSON-RPC.
    Kodi,
}

impl fmt::Display for RendererKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Upnp => "UPnP/DLNA",
            Self::Sonos => "Sonos",
            Self::Chromecast => "Chromecast",
            Self::Kodi => "Kodi",
        })
    }
}

/// What a renderer can do; drives which controls the UI shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// The renderer can preload a next track ([`Renderer::set_next`]) for gapless playback.
    pub gapless_next: bool,
    /// The renderer volume can be read and set.
    pub volume: bool,
    /// The renderer can be muted.
    pub mute: bool,
    /// The renderer supports seeking within a track.
    pub seek: bool,
    /// Speakers can be grouped (Sonos).
    pub groups: bool,
    /// MIME types the renderer declared it can play; empty when unknown.
    pub formats: Vec<String>,
}

impl Capabilities {
    /// Returns true if `mime` is playable, or if the supported formats are unknown.
    ///
    /// MIME parameters are ignored and common aliases (`audio/x-flac` vs `audio/flac`,
    /// `audio/mp3` vs `audio/mpeg`, `audio/x-wav` vs `audio/wav`) are treated as equal.
    #[must_use]
    pub fn supports_mime(&self, mime: &str) -> bool {
        if self.formats.is_empty() {
            return true;
        }
        let wanted = canonical_mime(mime);
        self.formats.iter().any(|f| {
            let f = canonical_mime(f);
            f == wanted || f == "*" || f == "*/*" || f == "audio/*"
        })
    }
}

/// Normalizes a MIME type: lowercase, parameters stripped, common aliases unified.
#[must_use]
pub fn canonical_mime(mime: &str) -> String {
    let base = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/x-flac" => "audio/flac".to_owned(),
        "audio/mp3" | "audio/x-mp3" | "audio/mpeg3" => "audio/mpeg".to_owned(),
        "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "audio/wav".to_owned(),
        "audio/x-aiff" => "audio/aiff".to_owned(),
        "audio/x-m4a" | "audio/m4a" | "audio/aac-adts" => "audio/mp4".to_owned(),
        "application/ogg" | "audio/x-ogg" => "audio/ogg".to_owned(),
        _ => base,
    }
}

/// A track to play on a renderer, already exposed over HTTP.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CastMedia {
    /// HTTP URL reachable by the renderer (see [`MediaServer::url`](crate::MediaServer::url)).
    pub url: String,
    /// MIME type of the bytes served at `url`.
    pub mime: String,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: Option<String>,
    /// Album title.
    pub album: Option<String>,
    /// HTTP URL of the cover art.
    pub art_url: Option<String>,
    /// Track duration, when known.
    pub duration: Option<Duration>,
    /// Size in bytes of the resource, when known (not for transcoded streams).
    pub size: Option<u64>,
    /// The URL serves a live transcode: no byte ranges, no known length.
    pub transcoded: bool,
}

/// Coarse transport state reported by a renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlaybackState {
    /// Nothing is playing or the transport is stopped.
    #[default]
    Stopped,
    /// Loading or buffering media.
    Buffering,
    /// Playing.
    Playing,
    /// Paused.
    Paused,
    /// The renderer reports that the current media reached its end.
    Finished,
}

impl PlaybackState {
    /// Returns true for states in which media is loaded on the renderer.
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Playing | Self::Paused | Self::Buffering)
    }
}

impl fmt::Display for PlaybackState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped",
            Self::Buffering => "buffering",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Finished => "finished",
        })
    }
}

/// A snapshot of a renderer's playback state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CastStatus {
    /// Transport state.
    pub state: PlaybackState,
    /// Position within the current track.
    pub position: Duration,
    /// Duration of the current track, when the renderer knows it.
    pub duration: Option<Duration>,
    /// Volume in `0.0..=1.0`, when the renderer exposes it.
    pub volume: Option<f32>,
    /// Mute state, when the renderer exposes it.
    pub muted: Option<bool>,
    /// URL of the media currently loaded, when the renderer reports it.
    pub current_url: Option<String>,
}

/// A remote playback device the player can send music to.
///
/// All methods block on the network; run them off the UI thread.
pub trait Renderer: Send + Sync + fmt::Debug {
    /// The protocol family.
    fn kind(&self) -> RendererKind;

    /// A stable identifier (UPnP UDN, Cast UUID, mDNS name).
    fn id(&self) -> &str;

    /// The human-readable device name.
    fn name(&self) -> &str;

    /// What this renderer supports.
    fn capabilities(&self) -> Capabilities;

    /// Loads `media`, starting at `start`, and begins playback if `autoplay` is set.
    ///
    /// Any previously queued next track is discarded.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer rejects the media or cannot be reached.
    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()>;

    /// Queues `media` to play right after the current track, or clears it with `None`.
    ///
    /// # Errors
    ///
    /// Returns an `is_unsupported` error when the renderer cannot preload tracks.
    fn set_next(&self, media: Option<&CastMedia>) -> Result<()>;

    /// Resumes or starts playback.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn play(&self) -> Result<()>;

    /// Pauses playback.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn pause(&self) -> Result<()>;

    /// Stops playback.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn stop(&self) -> Result<()>;

    /// Seeks to `position` within the current track.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn seek(&self, position: Duration) -> Result<()>;

    /// Sets the volume; `volume` is clamped to `0.0..=1.0`.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn set_volume(&self, volume: f32) -> Result<()>;

    /// Mutes or unmutes the renderer.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer refuses or cannot be reached.
    fn set_mute(&self, muted: bool) -> Result<()>;

    /// Queries the current playback state.
    ///
    /// # Errors
    ///
    /// Returns an error if the renderer cannot be reached or answers garbage.
    fn status(&self) -> Result<CastStatus>;
}

/// Converts a `0.0..=1.0` volume to an integer percentage.
pub(crate) fn volume_percent(volume: f32) -> u8 {
    // Clamped to 0..=100 first, so the float-to-int cast cannot truncate meaningfully.
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_aliases_match() {
        let caps = Capabilities {
            formats: vec!["audio/x-flac".into(), "audio/mpeg".into()],
            ..Capabilities::default()
        };
        assert!(caps.supports_mime("audio/flac"));
        assert!(caps.supports_mime("audio/mp3"));
        assert!(!caps.supports_mime("audio/ogg"));
        assert!(Capabilities::default().supports_mime("audio/dsd"));
    }

    #[test]
    fn volume_percent_clamps() {
        assert_eq!(volume_percent(0.5), 50);
        assert_eq!(volume_percent(2.0), 100);
        assert_eq!(volume_percent(-1.0), 0);
    }
}

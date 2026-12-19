//! Playing on a network renderer instead of the local output.

// Rust guideline compliant 2026-10-09

use std::{
    fmt, io,
    net::IpAddr,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use overture_cast::{
    Capabilities, CastMedia, MediaServer, PlaybackState, Renderer, RendererSession,
    ServerConfig, SessionEvent, Token, Transcode,
};
use overture_library::{Track, TrackId};

use crate::source::Source;

/// How often a renderer is asked for its status.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Where audio plays.
#[derive(Debug, Clone, Default)]
pub enum PlaybackTarget {
    /// This computer's output device.
    #[default]
    Local,
    /// A network renderer: UPnP/DLNA, Sonos, Chromecast or Kodi.
    Renderer(Arc<dyn Renderer>),
}

/// Where audio plays, without the renderer itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetKind {
    /// This computer's output device.
    #[default]
    Local,
    /// A network renderer.
    Renderer,
}

/// Why playback could not move to a renderer.
#[derive(Debug, thiserror::Error)]
pub enum CastError {
    /// The renderer refused or could not be reached.
    #[error("renderer: {0}")]
    Renderer(#[from] overture_cast::Error),
    /// The media server or the renderer session could not start.
    #[error("cast: {0}")]
    Io(#[from] io::Error),
    /// A local file must be served but the renderer's address is unknown.
    #[error("the network address of {0} is unknown; connect to it through discovery")]
    UnknownAddress(String),
}

/// A renderer under control, as the controller drives it.
pub(crate) trait Link: fmt::Debug {
    fn renderer(&self) -> &Arc<dyn Renderer>;
    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> overture_cast::Result<()>;
    fn set_next(&self, media: Option<&CastMedia>) -> overture_cast::Result<()>;
    fn play(&self) -> overture_cast::Result<()>;
    fn pause(&self) -> overture_cast::Result<()>;
    fn stop(&self) -> overture_cast::Result<()>;
    fn seek(&self, position: Duration) -> overture_cast::Result<()>;
    fn set_volume(&self, volume: f32) -> overture_cast::Result<()>;
    /// What happened since the last call.
    fn events(&self) -> Vec<SessionEvent>;
}

impl Link for RendererSession {
    fn renderer(&self) -> &Arc<dyn Renderer> {
        Self::renderer(self)
    }

    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> overture_cast::Result<()> {
        Self::load(self, media, start, autoplay)
    }

    fn set_next(&self, media: Option<&CastMedia>) -> overture_cast::Result<()> {
        Self::set_next(self, media)
    }

    fn play(&self) -> overture_cast::Result<()> {
        Self::play(self)
    }

    fn pause(&self) -> overture_cast::Result<()> {
        Self::pause(self)
    }

    fn stop(&self) -> overture_cast::Result<()> {
        Self::stop(self)
    }

    fn seek(&self, position: Duration) -> overture_cast::Result<()> {
        Self::seek(self, position)
    }

    fn set_volume(&self, volume: f32) -> overture_cast::Result<()> {
        Self::set_volume(self, volume)
    }

    fn events(&self) -> Vec<SessionEvent> {
        std::iter::from_fn(|| self.events().try_recv().ok()).collect()
    }
}

/// A track sent to the renderer.
#[derive(Debug, Clone)]
pub(crate) struct Sent {
    pub track: TrackId,
    pub url: String,
    /// The media server's handle, for local files.
    pub token: Option<Token>,
    /// Where the track starts in its file; non-zero for CUE sheet tracks.
    pub offset: Duration,
    /// Where it ends in its file, for CUE sheet tracks.
    pub end: Option<Duration>,
}

/// The renderer in use and what it plays.
#[derive(Debug)]
pub(crate) struct Remote {
    pub link: Box<dyn Link>,
    pub address: Option<IpAddr>,
    pub caps: Capabilities,
    pub current: Option<Sent>,
    pub next: Option<Sent>,
    /// Position within the current track.
    pub position: Duration,
    pub state: PlaybackState,
}

impl Remote {
    pub(crate) fn new(link: Box<dyn Link>, address: Option<IpAddr>) -> Self {
        let caps = link.renderer().capabilities();
        Self {
            link,
            address,
            caps,
            current: None,
            next: None,
            position: Duration::ZERO,
            state: PlaybackState::Stopped,
        }
    }

    /// The renderer's name.
    pub(crate) fn name(&self) -> String {
        self.link.renderer().name().to_owned()
    }
}

/// How a track reaches the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// The renderer fetches the URL itself.
    Direct { url: String, mime: &'static str },
    /// The media server shares the file, converted when the renderer cannot play it.
    Serve {
        path: PathBuf,
        mime: &'static str,
        transcode: Option<Transcode>,
    },
}

/// The MIME type of audio files with `extension`.
pub(crate) fn mime_for(extension: &str) -> &'static str {
    match extension.to_ascii_lowercase().as_str() {
        "flac" => "audio/flac",
        "m4a" | "m4b" | "mp4" | "aac" | "alac" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "aif" | "aiff" | "aifc" => "audio/aiff",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "dsf" => "audio/x-dsf",
        "dff" => "audio/x-dff",
        "wma" => "audio/x-ms-wma",
        "mka" => "audio/x-matroska",
        _ => "audio/mpeg",
    }
}

/// How a track from `source`, a file with `extension`, reaches a renderer able to do `caps`.
pub(crate) fn plan(source: &Source, extension: &str, caps: &Capabilities) -> Delivery {
    let mime = mime_for(extension);
    let path = match source {
        Source::Remote { url, .. } => {
            return Delivery::Direct {
                url: url.clone(),
                mime,
            };
        }
        Source::LocalFile(path) | Source::OfflineCached(path) | Source::Growing { path, .. } => {
            path.clone()
        }
    };
    let transcode = if caps.supports_mime(mime) {
        None
    } else if caps.supports_mime(Transcode::Flac.mime()) {
        Some(Transcode::Flac)
    } else if caps.supports_mime(Transcode::Wav.mime()) {
        Some(Transcode::Wav)
    } else {
        Some(Transcode::Mp3)
    };
    Delivery::Serve {
        path,
        mime,
        transcode,
    }
}

/// Exposes `track` to the renderer and describes it.
///
/// The media server starts on first use, transcoding with `ffmpeg`.
///
/// # Errors
///
/// Returns [`CastError::Io`] when the server cannot start or has no route
/// to the renderer, and [`CastError::UnknownAddress`] when the renderer's
/// address is unknown.
pub(crate) fn prepare(
    server: &mut Option<MediaServer>,
    ffmpeg: PathBuf,
    remote: &Remote,
    track: &Track,
    source: &Source,
) -> Result<(CastMedia, Sent), CastError> {
    let length = track
        .end
        .map_or(track.duration, |end| end.saturating_sub(track.start));
    let mut media = CastMedia {
        title: track.title.to_string(),
        artist: Some(track.artist.to_string()).filter(|artist| !artist.is_empty()),
        album: Some(track.album.to_string()).filter(|album| !album.is_empty()),
        duration: Some(length).filter(|length| !length.is_zero()),
        ..CastMedia::default()
    };
    let mut sent = Sent {
        track: track.id,
        url: String::new(),
        token: None,
        offset: track.start,
        end: track.end,
    };
    match plan(source, &track.extension(), &remote.caps) {
        Delivery::Direct { url, mime } => {
            media.url = url;
            media.mime = mime.to_owned();
        }
        Delivery::Serve {
            path,
            mime,
            transcode,
        } => {
            let address = remote
                .address
                .ok_or_else(|| CastError::UnknownAddress(remote.name()))?;
            if server.is_none() {
                *server = Some(MediaServer::start(ServerConfig {
                    ffmpeg,
                    ..ServerConfig::new()
                })?);
            }
            let Some(server) = server.as_ref() else {
                unreachable!("the media server was just started");
            };
            let token = server.add_track(path, mime, transcode, media.duration);
            media.url = server.url(&token, address)?;
            media.mime = server
                .served_mime(&token)
                .unwrap_or_else(|| transcode.map_or(mime, Transcode::mime).to_owned());
            media.size = server.served_size(&token);
            media.transcoded = transcode.is_some();
            sent.token = Some(token);
        }
    }
    sent.url.clone_from(&media.url);
    Ok((media, sent))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::testing::FakeRenderer;

    fn caps(formats: &[&str]) -> Capabilities {
        Capabilities {
            formats: formats.iter().map(|format| (*format).to_owned()).collect(),
            ..Capabilities::default()
        }
    }

    fn file(name: &str) -> Source {
        Source::LocalFile(PathBuf::from(name))
    }

    #[test]
    fn unsupported_formats_are_transcoded() {
        let flac_only = caps(&["audio/x-flac"]);
        assert_eq!(
            plan(&file("/a.flac"), "flac", &flac_only),
            Delivery::Serve {
                path: PathBuf::from("/a.flac"),
                mime: "audio/flac",
                transcode: None
            }
        );
        assert!(matches!(
            plan(&file("/a.m4a"), "m4a", &flac_only),
            Delivery::Serve {
                transcode: Some(Transcode::Flac),
                ..
            }
        ));
        assert!(matches!(
            plan(&file("/a.flac"), "flac", &caps(&["audio/mpeg"])),
            Delivery::Serve {
                transcode: Some(Transcode::Mp3),
                ..
            }
        ));
        assert!(matches!(
            plan(&file("/a.dsf"), "dsf", &caps(&["audio/wav", "audio/mpeg"])),
            Delivery::Serve {
                transcode: Some(Transcode::Wav),
                ..
            }
        ));
        assert!(matches!(
            plan(&file("/a.ape"), "ape", &caps(&[])),
            Delivery::Serve {
                transcode: None,
                ..
            }
        ));
    }

    #[test]
    fn remote_tracks_go_direct() {
        let source = Source::Remote {
            url: "https://example.org/song".to_owned(),
            headers: Vec::new(),
        };
        assert_eq!(
            plan(&source, "mp3", &caps(&["audio/flac"])),
            Delivery::Direct {
                url: "https://example.org/song".to_owned(),
                mime: "audio/mpeg"
            }
        );
    }

    #[test]
    fn local_files_are_served_once_the_address_is_known() {
        let renderer = FakeRenderer::new(caps(&["audio/flac"]), true);
        let track = Track {
            path: PathBuf::from("/music/song.flac"),
            title: Arc::from("Song"),
            duration: Duration::from_secs(100),
            ..Track::default()
        };
        let source = file("/music/song.flac");
        let mut server = None;
        let unknown = Remote::new(Box::new(renderer.link()), None);
        assert!(matches!(
            prepare(&mut server, PathBuf::from("ffmpeg"), &unknown, &track, &source),
            Err(CastError::UnknownAddress(_))
        ));
        assert!(server.is_none());
        let known = Remote::new(
            Box::new(renderer.link()),
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        );
        let (media, sent) = prepare(&mut server, PathBuf::from("ffmpeg"), &known, &track, &source)
            .expect("the file is served");
        assert!(media.url.starts_with("http://127.0.0.1:"), "{}", media.url);
        assert_eq!(media.mime, "audio/flac");
        assert!(!media.transcoded);
        assert_eq!(media.duration, Some(Duration::from_secs(100)));
        assert!(sent.token.is_some());
        assert_eq!(sent.url, media.url);
        assert!(server.is_some());
    }
}

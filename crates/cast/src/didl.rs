//! DIDL-Lite metadata, DLNA protocol info and UPnP time strings.
//!
//! UPnP renderers receive track metadata as a DIDL-Lite XML fragment passed in the
//! `CurrentURIMetaData` argument of `SetAVTransportURI`. The `<res>` element carries a
//! `protocolInfo` of the form `http-get:*:<mime>:<DLNA flags>`; the same DLNA flags are
//! returned by the media server in the `contentFeatures.dlna.org` header.

// Rust guideline compliant 2026-10-09

use std::fmt::Write as _;
use std::time::Duration;

use crate::renderer::{CastMedia, canonical_mime};
use crate::xml::{Element, escape};

/// DLNA flags for a streamed audio resource.
///
/// `0x01700000`: streaming transfer mode (bit 24), background transfer (bit 22), connection
/// stalling allowed (bit 21) and DLNA 1.5 (bit 20); followed by 24 reserved zero digits.
pub const STREAMING_FLAGS: &str = "01700000000000000000000000000000";

/// DLNA flags for an interactive resource such as cover art.
///
/// `0x00D00000`: interactive transfer mode (bit 23), background transfer and DLNA 1.5.
pub const INTERACTIVE_FLAGS: &str = "00D00000000000000000000000000000";

/// One entry of a UPnP `protocolInfo` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolInfo {
    /// Transport protocol, usually `http-get`.
    pub protocol: String,
    /// Network, usually `*`.
    pub network: String,
    /// The content MIME type.
    pub mime: String,
    /// Additional info such as DLNA flags.
    pub additional: String,
}

/// Parses a comma-separated `protocolInfo` list, skipping malformed entries.
#[must_use]
pub fn parse_protocol_info_list(list: &str) -> Vec<ProtocolInfo> {
    list.split(',')
        .filter_map(|entry| {
            let mut parts = entry.trim().splitn(4, ':');
            let protocol = parts.next()?.trim();
            let network = parts.next()?;
            let mime = parts.next()?;
            let additional = parts.next().unwrap_or("*");
            if protocol.is_empty() || mime.is_empty() {
                return None;
            }
            Some(ProtocolInfo {
                protocol: protocol.to_owned(),
                network: network.to_owned(),
                mime: mime.to_owned(),
                additional: additional.to_owned(),
            })
        })
        .collect()
}

/// The DLNA media profile name for a MIME type, when one applies.
#[must_use]
pub fn dlna_profile(mime: &str) -> Option<&'static str> {
    match canonical_mime(mime).as_str() {
        "audio/mpeg" => Some("MP3"),
        "audio/l16" => Some("LPCM"),
        "audio/mp4" => Some("AAC_ISO"),
        "image/jpeg" => Some("JPEG_TN"),
        "image/png" => Some("PNG_TN"),
        _ => None,
    }
}

/// Builds the `contentFeatures.dlna.org` value for a resource.
///
/// Byte-range seeking (`DLNA.ORG_OP=01`) is advertised for files served as-is;
/// transcoded streams advertise time-based seeking (`DLNA.ORG_OP=10`) and are flagged
/// as converted (`DLNA.ORG_CI=1`).
#[must_use]
pub fn content_features(mime: &str, transcoded: bool) -> String {
    let mut out = String::new();
    if let Some(profile) = dlna_profile(mime) {
        let _ = write!(out, "DLNA.ORG_PN={profile};");
    }
    let is_image = mime.starts_with("image/");
    let (op, ci) = if transcoded { ("10", "1") } else { ("01", "0") };
    let flags = if is_image {
        INTERACTIVE_FLAGS
    } else {
        STREAMING_FLAGS
    };
    let _ = write!(
        out,
        "DLNA.ORG_OP={op};DLNA.ORG_CI={ci};DLNA.ORG_FLAGS={flags}"
    );
    out
}

/// Builds an `http-get` protocol info string for a resource.
#[must_use]
pub fn protocol_info(mime: &str, transcoded: bool) -> String {
    format!("http-get:*:{mime}:{}", content_features(mime, transcoded))
}

/// Formats a duration as a UPnP time with milliseconds: `H:MM:SS.mmm`.
#[must_use]
pub fn format_duration(d: Duration) -> String {
    let total = d.as_secs();
    format!(
        "{}:{:02}:{:02}.{:03}",
        total / 3600,
        (total / 60) % 60,
        total % 60,
        d.subsec_millis()
    )
}

/// Formats a duration as a UPnP seek target: `H:MM:SS` (whole seconds).
#[must_use]
pub fn format_time(d: Duration) -> String {
    let total = d.as_secs();
    format!(
        "{}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

/// Parses a UPnP time such as `0:03:21`, `00:03:21.500` or `3:21`.
///
/// Returns `None` for `NOT_IMPLEMENTED`, empty strings and malformed input.
#[must_use]
pub fn parse_time(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (clock, fraction) = match text.split_once('.') {
        Some((c, f)) => (c, Some(f)),
        None => (text, None),
    };
    let mut seconds: u64 = 0;
    let mut fields = 0;
    for part in clock.split(':') {
        let value: u64 = part.trim_start_matches('+').parse().ok()?;
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
        fields += 1;
    }
    if fields == 0 || fields > 3 {
        return None;
    }
    let mut nanos = 0u32;
    if let Some(fraction) = fraction {
        // Either decimal digits ("500") or the rarely used "F0/F1" fraction form.
        if let Some((num, den)) = fraction.split_once('/') {
            let num: u64 = num.parse().ok()?;
            let den: u64 = den.parse().ok()?;
            if den == 0 || num >= den {
                return None;
            }
            nanos = u32::try_from(num * 1_000_000_000 / den).ok()?;
        } else if !fraction.is_empty() {
            let digits: String = fraction.chars().take(9).collect();
            let value: u32 = digits.parse().ok()?;
            nanos = value * 10u32.pow(9 - u32::try_from(digits.len()).ok()?);
        }
    }
    Some(Duration::new(seconds, nanos))
}

/// Builds a DIDL-Lite document describing `media` with the given resource `protocol_info`.
///
/// All text is XML-escaped. The result is itself escaped again when embedded in a SOAP
/// argument by [`soap::envelope`](crate::soap::envelope).
#[must_use]
pub fn didl_lite(media: &CastMedia, protocol_info: &str) -> String {
    let mut out = String::from(concat!(
        r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/""#,
        r#" xmlns:dc="http://purl.org/dc/elements/1.1/""#,
        r#" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/""#,
        r#" xmlns:dlna="urn:schemas-dlna-org:metadata-1-0/">"#,
        r#"<item id="1" parentID="0" restricted="1">"#
    ));
    let _ = write!(out, "<dc:title>{}</dc:title>", escape(&media.title));
    if let Some(artist) = &media.artist {
        let artist = escape(artist);
        let _ = write!(
            out,
            "<dc:creator>{artist}</dc:creator><upnp:artist>{artist}</upnp:artist>"
        );
    }
    if let Some(album) = &media.album {
        let _ = write!(out, "<upnp:album>{}</upnp:album>", escape(album));
    }
    if let Some(art) = &media.art_url {
        let _ = write!(
            out,
            r#"<upnp:albumArtURI dlna:profileID="JPEG_TN">{}</upnp:albumArtURI>"#,
            escape(art)
        );
    }
    out.push_str("<upnp:class>object.item.audioItem.musicTrack</upnp:class>");
    let _ = write!(out, r#"<res protocolInfo="{}""#, escape(protocol_info));
    if let Some(duration) = media.duration {
        let _ = write!(out, r#" duration="{}""#, format_duration(duration));
    }
    if let Some(size) = media.size {
        let _ = write!(out, r#" size="{size}""#);
    }
    let _ = write!(out, ">{}</res></item></DIDL-Lite>", escape(&media.url));
    out
}

/// Title, artist, album and resource URL read back from a DIDL-Lite document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DidlItem {
    /// `dc:title`.
    pub title: Option<String>,
    /// `upnp:artist` or `dc:creator`.
    pub artist: Option<String>,
    /// `upnp:album`.
    pub album: Option<String>,
    /// `upnp:albumArtURI`.
    pub art_url: Option<String>,
    /// Text of the first `res` element.
    pub url: Option<String>,
}

/// Parses the first item of a DIDL-Lite document, as returned in `TrackMetaData`.
///
/// Returns `None` when the text is empty, `NOT_IMPLEMENTED` or not DIDL-Lite.
#[must_use]
pub fn parse_didl_item(text: &str) -> Option<DidlItem> {
    let root = Element::parse(text).ok()?;
    if root.name != "DIDL-Lite" {
        return None;
    }
    let item = root.child("item").or_else(|| root.child("container"))?;
    let own = |s: &str| s.to_owned();
    Some(DidlItem {
        title: item.child_text("title").map(own),
        artist: item
            .child_text("artist")
            .or_else(|| item.child_text("creator"))
            .map(own),
        album: item.child_text("album").map(own),
        art_url: item.child_text("albumArtURI").map(own),
        url: item.child_text("res").map(own),
    })
}

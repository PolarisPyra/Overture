//! Remote media sources the user has configured.

// Rust guideline compliant 2026-10-09

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::secrets::SecretRef;

/// The protocol or service behind a media source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Subsonic, Navidrome, Airsonic, Gonic and other Subsonic API servers.
    Subsonic,
    /// Jellyfin media server.
    Jellyfin,
    /// Emby media server.
    Emby,
    /// Plex media server.
    Plex,
    /// Kodi media center through its JSON-RPC API.
    Kodi,
    /// `WebDAV` share.
    WebDav,
    /// SMB/CIFS share.
    Smb,
    /// FTP or FTPS server.
    Ftp,
    /// SFTP server.
    Sftp,
    /// `UPnP`/DLNA media server.
    Upnp,
    /// Google Drive.
    GoogleDrive,
    /// Dropbox.
    Dropbox,
    /// Microsoft `OneDrive`.
    OneDrive,
    /// Internet radio stations or podcast feeds added by URL.
    Http,
}

impl ProviderKind {
    /// Every kind, in the order the "add source" list shows them.
    pub const ALL: [Self; 14] = [
        Self::Subsonic,
        Self::Jellyfin,
        Self::Emby,
        Self::Plex,
        Self::Kodi,
        Self::WebDav,
        Self::Smb,
        Self::Ftp,
        Self::Sftp,
        Self::Upnp,
        Self::GoogleDrive,
        Self::Dropbox,
        Self::OneDrive,
        Self::Http,
    ];

    /// The name shown to the user.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Subsonic => "Subsonic",
            Self::Jellyfin => "Jellyfin",
            Self::Emby => "Emby",
            Self::Plex => "Plex",
            Self::Kodi => "Kodi",
            Self::WebDav => "WebDAV",
            Self::Smb => "SMB",
            Self::Ftp => "FTP",
            Self::Sftp => "SFTP",
            Self::Upnp => "UPnP / DLNA",
            Self::GoogleDrive => "Google Drive",
            Self::Dropbox => "Dropbox",
            Self::OneDrive => "OneDrive",
            Self::Http => "Web URL",
        }
    }
}

/// One configured media source.
///
/// The password, token or OAuth refresh token is never stored here; [`Self::secret`]
/// names the keyring entry holding it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderEntry {
    /// Stable identifier, unique among sources; also scopes the source's cached data.
    pub id: String,
    /// The protocol or service.
    pub kind: ProviderKind,
    /// Name shown in the sources list.
    pub name: String,
    /// Server address, share path or feed URL.
    pub url: String,
    /// Account name, empty when the source needs none.
    pub username: String,
    /// Keyring entry holding the password or token.
    pub secret: Option<SecretRef>,
    /// Whether the source is synced and browsed.
    pub enabled: bool,
    /// Kind-specific options such as `"library_id"` or `"allow_insecure_tls"`.
    pub options: BTreeMap<String, String>,
}

impl Default for ProviderEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: ProviderKind::Subsonic,
            name: String::new(),
            url: String::new(),
            username: String::new(),
            secret: None,
            enabled: true,
            options: BTreeMap::new(),
        }
    }
}

impl ProviderEntry {
    /// A new enabled source with a fresh random identifier.
    ///
    /// The secret reference is derived from the identifier, so callers can
    /// store the password right away with [`crate::secrets::Secrets::set`].
    #[must_use]
    pub fn new(kind: ProviderKind, name: &str, url: &str, username: &str) -> Self {
        let id = crate::random::token(8);
        Self {
            secret: Some(SecretRef::new(&format!("provider/{id}"))),
            id,
            kind,
            name: name.to_owned(),
            url: url.to_owned(),
            username: username.to_owned(),
            enabled: true,
            options: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_entries_get_unique_ids_and_secret_refs() {
        let a = ProviderEntry::new(ProviderKind::Jellyfin, "Home", "https://jf", "me");
        let b = ProviderEntry::new(ProviderKind::Jellyfin, "Home", "https://jf", "me");
        assert_ne!(a.id, b.id);
        assert_eq!(
            a.secret.as_ref().map(SecretRef::as_str),
            Some(format!("provider/{}", a.id).as_str())
        );
    }

    #[test]
    fn entry_round_trips_without_secret_values() {
        let entry = ProviderEntry::new(ProviderKind::Smb, "NAS", "smb://nas/music", "me");
        let json = serde_json::to_string(&entry).unwrap();
        let back: ProviderEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, entry);
        assert!(json.contains("\"kind\":\"smb\""));
    }
}

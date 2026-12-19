//! Credentials and client identity passed in by the caller.
//!
//! The system crate stores secrets; this crate only receives them. [`Secret`] wraps every
//! password and token so that `Debug` output, logs and error messages never contain them.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::time::Duration;

/// A password, token or key whose value is redacted in `Debug` and `Display`.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    /// Wraps a secret value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the secret value. Only pass it to the server that owns it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` when the secret is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Login data for one server account.
///
/// Which fields matter depends on the provider:
///
/// - Subsonic, Jellyfin, Emby, Kodi, WebDAV, SMB, Audiobookshelf: `url`, `username`, `password`.
/// - Jellyfin, Emby, Audiobookshelf may also receive a previously obtained `token` (and
///   `user_id`) to skip the password login.
/// - Plex: `url` of the server and `token` (from [`crate::plex::PinLogin`] or the user).
/// - Cloud storage uses [`crate::cloud::CloudConfig`] instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    /// Base URL of the server (`https://music.example.com`), or `smb://host/share` for SMB.
    pub url: String,
    /// User name.
    pub username: String,
    /// Password.
    pub password: Option<Secret>,
    /// Access token or API key.
    pub token: Option<Secret>,
    /// Server side user id that belongs to `token`.
    pub user_id: Option<String>,
}

impl Credentials {
    /// Creates password credentials.
    #[must_use]
    pub fn new(
        url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<Secret>,
    ) -> Self {
        Self {
            url: url.into(),
            username: username.into(),
            password: Some(password.into()),
            token: None,
            user_id: None,
        }
    }

    /// Creates token credentials.
    #[must_use]
    pub fn with_token(url: impl Into<String>, token: impl Into<Secret>) -> Self {
        Self {
            url: url.into(),
            username: String::new(),
            password: None,
            token: Some(token.into()),
            user_id: None,
        }
    }

    pub(crate) fn password_str(&self) -> &str {
        self.password.as_ref().map_or("", Secret::expose)
    }

    /// The URL without trailing slashes.
    pub(crate) fn base_url(&self) -> &str {
        self.url.trim_end_matches('/')
    }
}

/// How this application identifies itself to servers.
///
/// `device_id` must be stable per installation: Jellyfin, Emby and Plex key sessions and
/// devices on it. The system crate should generate one once and persist it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClientInfo {
    /// Application name.
    pub name: String,
    /// Application version.
    pub version: String,
    /// Stable per-installation identifier.
    pub device_id: String,
    /// Human readable device name (host name).
    pub device_name: String,
}

impl ClientInfo {
    /// Creates client info for this application with the given device id and name.
    #[must_use]
    pub fn new(device_id: impl Into<String>, device_name: impl Into<String>) -> Self {
        Self {
            name: "Overture".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            device_id: device_id.into(),
            device_name: device_name.into(),
        }
    }
}

impl Default for ClientInfo {
    fn default() -> Self {
        Self::new("overture-desktop", "Overture Desktop")
    }
}

/// Network settings shared by all HTTP based providers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HttpConfig {
    /// Time allowed to establish a connection.
    pub connect_timeout: Duration,
    /// Time allowed for the server to start answering.
    pub response_timeout: Duration,
    /// Accept self-signed or otherwise invalid TLS certificates (common on home servers).
    pub accept_invalid_certs: bool,
    /// `User-Agent` header value.
    pub user_agent: String,
}

impl HttpConfig {
    /// Creates the default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            // Home servers on a LAN answer in milliseconds; 15 s leaves room for waking disks
            // and slow VPNs without hanging the UI for long when a server is gone.
            connect_timeout: Duration::from_secs(15),
            // Large Subsonic search3 pages or Plex section listings can take a while on big
            // libraries; 120 s avoids spurious failures during the initial sync.
            response_timeout: Duration::from_secs(120),
            accept_invalid_certs: false,
            user_agent: format!("Overture/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// Everything a server provider needs to connect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderConfig {
    /// Stable id of this account in the application (used as the provider id).
    pub id: String,
    /// User visible account name.
    pub name: String,
    /// Login data.
    pub credentials: Credentials,
    /// Client identity.
    pub client: ClientInfo,
    /// Network settings.
    pub http: HttpConfig,
}

impl ProviderConfig {
    /// Creates a configuration with default client and network settings.
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>, credentials: Credentials) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            credentials,
            client: ClientInfo::default(),
            http: HttpConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_render() {
        let key = "552d3454-d0d5-445d-ab9f-ef2ae3a8896a";
        let secret = Secret::new(key);
        assert!(!format!("{secret:?}").contains(key));
        assert!(!format!("{secret}").contains(key));
        let mut credentials = Credentials::new("https://h", "bob", key);
        credentials.token = Some(Secret::new(key));
        let config = ProviderConfig::new("a", "b", credentials);
        let rendered = format!("{config:?}");
        assert!(rendered.contains("bob"));
        assert!(!rendered.contains(key));
        assert_eq!(config.credentials.password_str(), key);
    }

    #[test]
    fn base_url_trims_slashes() {
        let credentials = Credentials::new("https://h/music//", "u", "p");
        assert_eq!(credentials.base_url(), "https://h/music");
    }
}

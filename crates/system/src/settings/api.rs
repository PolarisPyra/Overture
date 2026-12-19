//! The local control API (see [`crate::api`]).

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use crate::secrets::SecretRef;

/// Port the local control API listens on unless the user picks another.
///
/// An unassigned port in the IANA user range, chosen so it does not collide
/// with common media servers (Subsonic 4040, Jellyfin 8096, Plex 32400).
pub const DEFAULT_API_PORT: u16 = 8457;

/// Local control API options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiSettings {
    /// Whether the API server runs.
    pub enabled: bool,
    /// TCP port on 127.0.0.1.
    pub port: u16,
    /// Keyring entry holding the access token clients must send.
    pub token: Option<SecretRef>,
}

impl Default for ApiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_API_PORT,
            token: Some(SecretRef::new("api/token")),
        }
    }
}

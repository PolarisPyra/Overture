//! Building provider clients from configuration entries and stored secrets.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use overture_providers::audiobookshelf::Audiobookshelf;
use overture_providers::cloud::oauth::{OAuthClient, OAuthTokens};
use overture_providers::cloud::{CloudConfig, CloudDrive, CloudService};
use overture_providers::jellyfin::Jellyfin;
use overture_providers::kodi::Kodi;
use overture_providers::plex::Plex;
use overture_providers::subsonic::{Subsonic, SubsonicOptions};
use overture_providers::webdav::WebDav;
use overture_providers::{Credentials, HttpConfig, Provider, ProviderConfig, ProviderKind, Secret};
use overture_system::secrets::{SecretRef, Secrets};
use overture_system::settings::{ProviderEntry, ProviderKind as EntryKind};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Keys of [`ProviderEntry::options`] understood by the services.
pub mod provider_options {
    /// `"true"` accepts self-signed or otherwise invalid TLS certificates.
    pub const ALLOW_INSECURE_TLS: &str = "allow_insecure_tls";
    /// `"true"` makes Subsonic send the password instead of a salted token.
    pub const LEGACY_AUTH: &str = "legacy_auth";
    /// Minutes between automatic syncs; absent or `0` disables them.
    pub const SYNC_INTERVAL_MINUTES: &str = "sync_interval_minutes";
    /// Highest streaming bitrate in kbit/s to ask the server for; absent streams the original.
    pub const STREAM_MAX_BITRATE_KBPS: &str = "stream_max_bitrate_kbps";
    /// Format to ask the server to transcode streams to, such as `opus`.
    pub const STREAM_FORMAT: &str = "stream_format";
    /// OAuth client id the user registered with the cloud service (Google Drive, Dropbox,
    /// `OneDrive`). Overture ships no client id; the client secret, when the service needs
    /// one, is stored with [`super::client_secret_ref`].
    pub const CLIENT_ID: &str = "client_id";
    /// Fixed loopback port registered as the OAuth redirect URI.
    pub const REDIRECT_PORT: &str = "redirect_port";
    /// Folder of a cloud drive to index instead of the whole drive.
    pub const ROOT: &str = "root";
}

/// The secret holding the OAuth client secret of cloud provider `id`.
#[must_use]
pub fn client_secret_ref(id: &str) -> SecretRef {
    SecretRef::new(&format!("provider/{id}/client_secret"))
}

/// The secret holding the password, token or OAuth tokens of `entry`.
pub(crate) fn secret_ref(entry: &ProviderEntry) -> SecretRef {
    entry
        .secret
        .clone()
        .unwrap_or_else(|| SecretRef::new(&format!("provider/{}", entry.id)))
}

/// The provider implementation for a configured kind, if Overture has one.
#[must_use]
pub fn provider_kind(kind: EntryKind) -> Option<ProviderKind> {
    Some(match kind {
        EntryKind::Subsonic => ProviderKind::Subsonic,
        EntryKind::Jellyfin => ProviderKind::Jellyfin,
        EntryKind::Emby => ProviderKind::Emby,
        EntryKind::Plex => ProviderKind::Plex,
        EntryKind::Kodi => ProviderKind::Kodi,
        EntryKind::WebDav => ProviderKind::WebDav,
        EntryKind::Smb => ProviderKind::Smb,
        EntryKind::GoogleDrive => ProviderKind::GoogleDrive,
        EntryKind::Dropbox => ProviderKind::Dropbox,
        EntryKind::OneDrive => ProviderKind::OneDrive,
        // Audiobookshelf servers are HTTP sources with a `"service"` option; see
        // `entry_provider_kind`. FTP, SFTP and UPnP have no provider implementation.
        EntryKind::Http | EntryKind::Ftp | EntryKind::Sftp | EntryKind::Upnp => return None,
    })
}

/// Resolves the provider kind of `entry`, including Audiobookshelf HTTP sources.
pub(crate) fn entry_provider_kind(entry: &ProviderEntry) -> Option<ProviderKind> {
    if entry.kind == EntryKind::Http
        && entry.options.get("service").map(String::as_str) == Some("audiobookshelf")
    {
        return Some(ProviderKind::Audiobookshelf);
    }
    provider_kind(entry.kind)
}

/// OAuth tokens as stored in the secret store.
#[derive(Serialize, Deserialize)]
struct StoredTokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    api_host: Option<String>,
}

/// Serializes OAuth tokens for the secret store.
pub(crate) fn encode_tokens(tokens: &OAuthTokens) -> String {
    let stored = StoredTokens {
        access_token: tokens.access_token.expose().to_owned(),
        refresh_token: tokens.refresh_token.as_ref().map(|t| t.expose().to_owned()),
        expires_at: tokens.expires_at,
        api_host: tokens.api_host.clone(),
    };
    serde_json::to_string(&stored).unwrap_or_default()
}

fn decode_tokens(text: &str) -> Option<OAuthTokens> {
    let stored: StoredTokens = serde_json::from_str(text).ok()?;
    Some(OAuthTokens {
        access_token: Secret::new(stored.access_token),
        refresh_token: stored.refresh_token.map(Secret::new),
        expires_at: stored.expires_at,
        api_host: stored.api_host,
    })
}

fn flag(entry: &ProviderEntry, key: &str) -> bool {
    entry.options.get(key).is_some_and(|value| value == "true")
}

/// Builds the client for `entry`.
///
/// `secret` is the stored password, token or (for cloud drives) encoded OAuth tokens;
/// `secrets` lets cloud drives read their client secret and persist refreshed tokens.
pub(crate) fn build(
    entry: &ProviderEntry,
    secret: Option<String>,
    secrets: Option<&Arc<Secrets>>,
) -> Result<Arc<dyn Provider>> {
    let kind = entry_provider_kind(entry)
        .ok_or_else(|| Error::unsupported(format!("{:?} sources", entry.kind)))?;
    let http = HttpConfig {
        accept_invalid_certs: flag(entry, provider_options::ALLOW_INSECURE_TLS),
        ..HttpConfig::default()
    };
    let credentials = Credentials {
        url: entry.url.clone(),
        username: entry.username.clone(),
        password: None,
        token: None,
        user_id: None,
    };
    let mut config = ProviderConfig::new(entry.id.clone(), entry.name.clone(), credentials);
    config.http = http.clone();
    if kind == ProviderKind::Plex {
        config.credentials.token = secret.clone().map(Secret::new);
    } else {
        config.credentials.password = secret.clone().map(Secret::new);
    }
    let provider: Arc<dyn Provider> = match kind {
        ProviderKind::Subsonic => Arc::new(Subsonic::new(
            config,
            SubsonicOptions {
                legacy_auth: flag(entry, provider_options::LEGACY_AUTH),
            },
        )),
        ProviderKind::Jellyfin => Arc::new(Jellyfin::new(config)),
        ProviderKind::Emby => Arc::new(Jellyfin::emby(config)),
        ProviderKind::Plex => Arc::new(Plex::new(config)?),
        ProviderKind::Kodi => Arc::new(Kodi::new(config)),
        ProviderKind::WebDav => Arc::new(WebDav::new(config)?),
        #[cfg(not(target_os = "linux"))]
        ProviderKind::Smb => return Err(Error::unsupported("SMB shares".to_owned())),
        #[cfg(target_os = "linux")]
        ProviderKind::Smb => Arc::new(overture_providers::smb::Smb::new(config)?),
        ProviderKind::Audiobookshelf => Arc::new(Audiobookshelf::new(config)),
        ProviderKind::GoogleDrive
        | ProviderKind::OneDrive
        | ProviderKind::Dropbox
        | ProviderKind::Box
        | ProviderKind::PCloud => Arc::new(cloud(entry, kind, secret, secrets, http)?),
    };
    Ok(provider)
}

fn cloud(
    entry: &ProviderEntry,
    kind: ProviderKind,
    secret: Option<String>,
    secrets: Option<&Arc<Secrets>>,
    http: HttpConfig,
) -> Result<CloudDrive> {
    let service = CloudService::ALL
        .into_iter()
        .find(|service| service.kind() == kind)
        .ok_or_else(|| Error::unsupported(format!("{kind:?}")))?;
    let client_id = entry
        .options
        .get(provider_options::CLIENT_ID)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            Error::invalid(format!(
                "{} needs the OAuth client id you registered at {}",
                entry.name,
                service.registration_url()
            ))
        })?;
    let client_secret = match secrets {
        Some(secrets) => secrets
            .get(&client_secret_ref(&entry.id))?
            .map(|secret| Secret::new(secret.expose())),
        None => None,
    };
    let tokens = secret
        .as_deref()
        .and_then(decode_tokens)
        .ok_or_else(|| Error::invalid(format!("{} is not signed in", entry.name)))?;
    let config = CloudConfig {
        id: entry.id.clone(),
        name: entry.name.clone(),
        service,
        client: OAuthClient {
            client_id: client_id.clone(),
            client_secret,
            redirect_port: entry
                .options
                .get(provider_options::REDIRECT_PORT)
                .and_then(|port| port.parse().ok()),
        },
        tokens,
        root: entry.options.get(provider_options::ROOT).cloned(),
        http,
    };
    let mut drive = CloudDrive::new(config)?;
    if let Some(secrets) = secrets {
        let secrets = Arc::clone(secrets);
        let name = secret_ref(entry);
        drive = drive.with_token_listener(Arc::new(move |tokens: &OAuthTokens| {
            // A failed write only means the next start refreshes the token again.
            drop(secrets.set(&name, &encode_tokens(tokens)));
        }));
    }
    Ok(drive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_kinds() {
        assert_eq!(provider_kind(EntryKind::Subsonic), Some(ProviderKind::Subsonic));
        assert_eq!(provider_kind(EntryKind::OneDrive), Some(ProviderKind::OneDrive));
        assert_eq!(provider_kind(EntryKind::Ftp), None);
        let mut entry = ProviderEntry::new(EntryKind::Http, "Books", "http://abs", "me");
        assert_eq!(entry_provider_kind(&entry), None);
        entry.options.insert("service".into(), "audiobookshelf".into());
        assert_eq!(entry_provider_kind(&entry), Some(ProviderKind::Audiobookshelf));
    }

    #[test]
    fn builds_subsonic_and_rejects_unsupported() {
        let entry = ProviderEntry::new(EntryKind::Subsonic, "Home", "http://127.0.0.1:1", "me");
        let provider = build(&entry, Some("pw".into()), None).unwrap();
        assert_eq!(provider.kind(), ProviderKind::Subsonic);
        assert_eq!(provider.id(), entry.id);
        let ftp = ProviderEntry::new(EntryKind::Ftp, "FTP", "ftp://x", "me");
        assert!(build(&ftp, None, None).unwrap_err().is_unsupported());
    }

    #[test]
    fn cloud_needs_client_id_and_tokens() {
        let mut entry = ProviderEntry::new(EntryKind::Dropbox, "Box", "", "");
        assert!(build(&entry, None, None).unwrap_err().is_invalid());
        entry
            .options
            .insert(provider_options::CLIENT_ID.into(), "client".into());
        assert!(build(&entry, None, None).unwrap_err().is_invalid());
        let tokens = OAuthTokens {
            access_token: Secret::new("access"),
            refresh_token: Some(Secret::new("refresh")),
            expires_at: Some(42),
            api_host: None,
        };
        let encoded = encode_tokens(&tokens);
        assert_eq!(decode_tokens(&encoded), Some(tokens));
        let drive = build(&entry, Some(encoded), None).unwrap();
        assert_eq!(drive.kind(), ProviderKind::Dropbox);
    }
}

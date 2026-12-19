//! The error type shared by every provider.
//!
//! Every fallible operation in this crate returns [`ProviderError`]. The variants are coarse on
//! purpose: callers mostly need to know whether to ask the user for new credentials
//! ([`ProviderError::Auth`]), retry later ([`ProviderError::is_transient`]) or hide a feature
//! ([`ProviderError::NotSupported`]).

// Rust guideline compliant 2026-10-09

use crate::model::ProviderKind;

/// Errors returned by provider operations.
///
/// Messages never contain secrets: URLs are reported without their query string because
/// several servers (Subsonic, Plex) carry tokens there.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderError {
    /// The server rejected the credentials or the session expired.
    #[error("authentication failed: {0}")]
    Auth(String),
    /// The server could not be reached or the connection broke mid-transfer.
    #[error("network error: {0}")]
    Network(String),
    /// The server answered with an unexpected HTTP status.
    #[error("HTTP {status}: {message}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Short excerpt of the response body or the reason phrase.
        message: String,
    },
    /// The server answered with a payload that could not be interpreted.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The server reported an application-level failure (for example a Subsonic error code).
    #[error("server error {code}: {message}")]
    Server {
        /// Server specific error code.
        code: i64,
        /// Message sent by the server.
        message: String,
    },
    /// The requested item does not exist on the server.
    #[error("not found: {0}")]
    NotFound(String),
    /// The provider or server has no such capability.
    #[error("{provider} does not support {operation}")]
    NotSupported {
        /// Provider that lacks the capability.
        provider: ProviderKind,
        /// Name of the operation that was requested.
        operation: &'static str,
    },
    /// The operation was cancelled through its [`crate::CancelToken`].
    #[error("operation cancelled")]
    Cancelled,
    /// Local file system failure, for example while writing a download.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

impl ProviderError {
    /// Returns `true` when the user must re-enter credentials or log in again.
    #[must_use]
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::Auth(_))
    }

    /// Returns `true` when retrying the same request later may succeed.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Http { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    pub(crate) fn unsupported(provider: ProviderKind, operation: &'static str) -> Self {
        Self::NotSupported {
            provider,
            operation,
        }
    }

    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol(message.into())
    }
}

impl From<ureq::Error> for ProviderError {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::StatusCode(status @ (401 | 403)) => {
                Self::Auth(format!("server answered HTTP {status}"))
            }
            ureq::Error::StatusCode(404) => Self::NotFound("server answered HTTP 404".into()),
            ureq::Error::StatusCode(status) => Self::Http {
                status,
                message: String::new(),
            },
            other => Self::Network(other.to_string()),
        }
    }
}

impl From<serde_json::Error> for ProviderError {
    fn from(error: serde_json::Error) -> Self {
        Self::Protocol(format!("invalid JSON: {error}"))
    }
}

impl From<quick_xml::Error> for ProviderError {
    fn from(error: quick_xml::Error) -> Self {
        Self::Protocol(format!("invalid XML: {error}"))
    }
}

/// Result alias used throughout the crate.
pub type Result<T, E = ProviderError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_errors() {
        assert!(ProviderError::Auth("x".into()).is_auth());
        assert!(ProviderError::Network("x".into()).is_transient());
        assert!(
            ProviderError::Http {
                status: 503,
                message: String::new()
            }
            .is_transient()
        );
        assert!(
            !ProviderError::Http {
                status: 400,
                message: String::new()
            }
            .is_transient()
        );
        let unsupported = ProviderError::unsupported(ProviderKind::WebDav, "ratings");
        assert_eq!(unsupported.to_string(), "WebDAV does not support ratings");
    }

    #[test]
    fn maps_ureq_status_codes() {
        assert!(ProviderError::from(ureq::Error::StatusCode(401)).is_auth());
        assert!(matches!(
            ProviderError::from(ureq::Error::StatusCode(404)),
            ProviderError::NotFound(_)
        ));
    }
}

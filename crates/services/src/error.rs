//! The error type shared by every service.

// Rust guideline compliant 2026-10-09

use std::backtrace::Backtrace;
use std::fmt;

use overture_library::DatabaseError;
use overture_providers::ProviderError;
use overture_system::backup::BackupError;
use overture_system::secrets::SecretError;

/// A service operation failed.
///
/// Use the `is_*` methods to react to specific causes; the message from [`fmt::Display`]
/// is meant for the user and never contains secrets.
pub struct Error {
    kind: ErrorKind,
    backtrace: Backtrace,
}

#[derive(Debug)]
enum ErrorKind {
    Provider(ProviderError),
    Database(DatabaseError),
    Online(overture_online::Error),
    Secrets(SecretError),
    Backup(BackupError),
    Io(std::io::Error),
    NotFound(String),
    Unsupported(String),
    Invalid(String),
    Cancelled,
}

impl Error {
    fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    pub(crate) fn not_found(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound(what.into()))
    }

    pub(crate) fn unsupported(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported(what.into()))
    }

    pub(crate) fn invalid(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid(what.into()))
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled)
    }

    /// Whether a track, provider, playlist or other item does not exist.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        match &self.kind {
            ErrorKind::NotFound(_) => true,
            ErrorKind::Provider(error) => matches!(error, ProviderError::NotFound(_)),
            ErrorKind::Online(error) => error.is_not_found(),
            _ => false,
        }
    }

    /// Whether the operation is not available for this kind of source or setup.
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        match &self.kind {
            ErrorKind::Unsupported(_) => true,
            ErrorKind::Provider(error) => matches!(error, ProviderError::NotSupported { .. }),
            _ => false,
        }
    }

    /// Whether a server rejected the credentials; the user must sign in again.
    #[must_use]
    pub fn is_auth(&self) -> bool {
        match &self.kind {
            ErrorKind::Provider(error) => error.is_auth(),
            ErrorKind::Online(error) => error.is_auth(),
            _ => false,
        }
    }

    /// Whether retrying later may succeed, such as after a network failure.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match &self.kind {
            ErrorKind::Provider(error) => error.is_transient(),
            ErrorKind::Online(error) => error.is_transport() || error.is_retryable(),
            _ => false,
        }
    }

    /// Whether the operation was cancelled by the caller.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match &self.kind {
            ErrorKind::Cancelled => true,
            ErrorKind::Provider(error) => matches!(error, ProviderError::Cancelled),
            _ => false,
        }
    }

    /// Whether the input or the configuration is invalid.
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        matches!(self.kind, ErrorKind::Invalid(_))
    }

    /// Whether reading or writing a local file or the database failed.
    #[must_use]
    pub fn is_storage(&self) -> bool {
        matches!(
            self.kind,
            ErrorKind::Io(_) | ErrorKind::Database(_) | ErrorKind::Secrets(_) | ErrorKind::Backup(_)
        )
    }

    /// Where the error was created, when `RUST_BACKTRACE` is set.
    #[must_use]
    pub fn backtrace(&self) -> &Backtrace {
        &self.backtrace
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error").field("kind", &self.kind).finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Provider(error) => write!(f, "{error}"),
            ErrorKind::Database(error) => write!(f, "library database: {error}"),
            ErrorKind::Online(error) => write!(f, "{error}"),
            ErrorKind::Secrets(error) => write!(f, "secret store: {error}"),
            ErrorKind::Backup(error) => write!(f, "backup: {error}"),
            ErrorKind::Io(error) => write!(f, "{error}"),
            ErrorKind::NotFound(what) => write!(f, "{what} not found"),
            ErrorKind::Unsupported(what) => write!(f, "not supported: {what}"),
            ErrorKind::Invalid(what) => write!(f, "{what}"),
            ErrorKind::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Provider(error) => Some(error),
            ErrorKind::Database(error) => Some(error),
            ErrorKind::Online(error) => Some(error),
            ErrorKind::Secrets(error) => Some(error),
            ErrorKind::Backup(error) => Some(error),
            ErrorKind::Io(error) => Some(error),
            ErrorKind::NotFound(_)
            | ErrorKind::Unsupported(_)
            | ErrorKind::Invalid(_)
            | ErrorKind::Cancelled => None,
        }
    }
}

macro_rules! from_error {
    ($source:ty, $variant:ident) => {
        impl From<$source> for Error {
            fn from(error: $source) -> Self {
                Self::new(ErrorKind::$variant(error))
            }
        }
    };
}

from_error!(ProviderError, Provider);
from_error!(DatabaseError, Database);
from_error!(overture_online::Error, Online);
from_error!(SecretError, Secrets);
from_error!(BackupError, Backup);
from_error!(std::io::Error, Io);

/// Results of service operations.
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_causes() {
        assert!(Error::not_found("track 3").is_not_found());
        assert!(Error::cancelled().is_cancelled());
        assert!(Error::from(ProviderError::Cancelled).is_cancelled());
        assert!(Error::from(ProviderError::Auth("no".into())).is_auth());
        assert!(Error::invalid("bad").is_invalid());
        assert!(Error::from(std::io::Error::other("disk")).is_storage());
        assert_eq!(Error::unsupported("FTP").to_string(), "not supported: FTP");
        assert!(Error::unsupported("FTP").is_unsupported());
    }
}

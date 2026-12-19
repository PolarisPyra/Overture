//! The error type shared by every play-on backend.

// Rust guideline compliant 2026-10-09

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt;

/// Result alias used throughout this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Internal classification of a failure; exposed through `Error::is_*` helpers.
#[derive(Debug)]
pub(crate) enum ErrorKind {
    Io(std::io::Error),
    Http(String),
    Status(u16),
    Xml(String),
    Json(serde_json::Error),
    Soap {
        code: Option<u32>,
        description: String,
    },
    Protocol(String),
    Tls(String),
    Unsupported(String),
    Timeout(String),
    Closed,
}

/// A failure while discovering, serving to or controlling a play-on target.
///
/// Use the `is_*` helpers and accessors to branch on the failure class; the
/// `Display` output is a human-readable summary suitable for logs and toasts.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    backtrace: Backtrace,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Protocol(message.into()))
    }

    pub(crate) fn xml(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Xml(message.into()))
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported(message.into()))
    }

    pub(crate) fn timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Timeout(message.into()))
    }

    pub(crate) fn tls(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Tls(message.into()))
    }

    pub(crate) fn closed() -> Self {
        Self::new(ErrorKind::Closed)
    }

    pub(crate) fn status(code: u16) -> Self {
        Self::new(ErrorKind::Status(code))
    }

    pub(crate) fn soap(code: Option<u32>, description: impl Into<String>) -> Self {
        Self::new(ErrorKind::Soap {
            code,
            description: description.into(),
        })
    }

    /// Returns true when the failure came from the operating system's I/O layer.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }

    /// Returns true when the target did not answer in time.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        match &self.kind {
            ErrorKind::Timeout(_) => true,
            ErrorKind::Io(e) => matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            _ => false,
        }
    }

    /// Returns true when the target sent something this crate could not understand.
    #[must_use]
    pub fn is_protocol(&self) -> bool {
        matches!(
            self.kind,
            ErrorKind::Protocol(_) | ErrorKind::Xml(_) | ErrorKind::Json(_) | ErrorKind::Http(_)
        )
    }

    /// Returns true when the target does not support the requested operation or format.
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        matches!(self.kind, ErrorKind::Unsupported(_))
    }

    /// Returns true when the connection to the target has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        matches!(self.kind, ErrorKind::Closed)
    }

    /// Returns true when a UPnP device answered with a SOAP fault.
    #[must_use]
    pub fn is_soap_fault(&self) -> bool {
        matches!(self.kind, ErrorKind::Soap { .. })
    }

    /// The UPnP `errorCode` of a SOAP fault, such as 701 "Transition not available".
    #[must_use]
    pub fn upnp_error_code(&self) -> Option<u32> {
        match self.kind {
            ErrorKind::Soap { code, .. } => code,
            _ => None,
        }
    }

    /// The HTTP status code of an unexpected HTTP response, if that caused the error.
    #[must_use]
    pub fn http_status(&self) -> Option<u16> {
        match self.kind {
            ErrorKind::Status(code) => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Io(e) => write!(f, "network I/O failed: {e}")?,
            ErrorKind::Http(m) => write!(f, "HTTP request failed: {m}")?,
            ErrorKind::Status(c) => write!(f, "unexpected HTTP status {c}")?,
            ErrorKind::Xml(m) => write!(f, "malformed XML: {m}")?,
            ErrorKind::Json(e) => write!(f, "malformed JSON: {e}")?,
            ErrorKind::Soap { code, description } => match code {
                Some(c) => write!(f, "UPnP action failed with error {c}: {description}")?,
                None => write!(f, "UPnP action failed: {description}")?,
            },
            ErrorKind::Protocol(m) => write!(f, "protocol error: {m}")?,
            ErrorKind::Tls(m) => write!(f, "TLS failure: {m}")?,
            ErrorKind::Unsupported(m) => write!(f, "not supported by the target: {m}")?,
            ErrorKind::Timeout(m) => write!(f, "timed out: {m}")?,
            ErrorKind::Closed => write!(f, "connection to the target is closed")?,
        }
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(e) => Some(e),
            ErrorKind::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new(ErrorKind::Io(e))
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new(ErrorKind::Json(e))
    }
}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Io(io) => Self::new(ErrorKind::Io(io)),
            ureq::Error::Timeout(t) => Self::new(ErrorKind::Timeout(t.to_string())),
            ureq::Error::StatusCode(c) => Self::new(ErrorKind::Status(c)),
            other => Self::new(ErrorKind::Http(other.to_string())),
        }
    }
}

impl From<rustls::Error> for Error {
    fn from(e: rustls::Error) -> Self {
        Self::new(ErrorKind::Tls(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soap_fault_exposes_code() {
        let e = Error::soap(Some(701), "Transition not available");
        assert!(e.is_soap_fault());
        assert_eq!(e.upnp_error_code(), Some(701));
        assert!(e.to_string().contains("701"));
    }

    #[test]
    fn io_timeouts_count_as_timeouts() {
        let e = Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        assert!(e.is_timeout());
        assert!(e.is_io());
    }
}

//! The error type shared by every online service in this crate.

// Rust guideline compliant 2026-10-09

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt;

/// Last.fm error codes that mean "try again later".
///
/// 11 is "service offline", 16 "temporarily unavailable" and 29 "rate limit exceeded"
/// (see <https://www.last.fm/api/errorcodes>). Requests failing with these must be retried,
/// never dropped.
const LASTFM_RETRYABLE: [i64; 3] = [11, 16, 29];

/// Last.fm error codes that mean the credentials or the session are invalid.
///
/// 4 "authentication failed", 9 "invalid session key", 10 "invalid API key",
/// 14 "token not authorized", 15 "token expired", 26 "suspended API key".
const LASTFM_AUTH: [i64; 6] = [4, 9, 10, 14, 15, 26];

/// A failed request to an online service.
///
/// Use the `is_*` helpers to decide how to react: [`Error::is_retryable`] errors (no network,
/// server errors, rate limiting) should be retried later, [`Error::is_auth`] errors need the
/// user to sign in again, anything else is a permanent rejection of that particular request.
pub struct Error {
    kind: ErrorKind,
    backtrace: Backtrace,
}

#[derive(Debug)]
pub(crate) enum ErrorKind {
    /// The request never got an HTTP answer (DNS, connection, TLS, timeout).
    Transport(String),
    /// The server answered with a non-success HTTP status.
    Status { code: u16, body: String },
    /// The service answered with an error document (for example a Last.fm `error` field).
    Api { code: i64, message: String },
    /// The answer could not be understood.
    Parse(String),
    /// A local file could not be read or written.
    Io(std::io::Error),
    /// The caller passed something the service cannot accept.
    Invalid(String),
}

impl Error {
    pub(crate) fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    pub(crate) fn status(code: u16, body: impl Into<String>) -> Self {
        Self::new(ErrorKind::Status {
            code,
            body: body.into(),
        })
    }

    pub(crate) fn api(code: i64, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Api {
            code,
            message: message.into(),
        })
    }

    pub(crate) fn parse(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Parse(message.into()))
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid(message.into()))
    }

    /// Returns the body of an HTTP error answer.
    pub(crate) fn status_body(&self) -> Option<&str> {
        match &self.kind {
            ErrorKind::Status { body, .. } => Some(body),
            _ => None,
        }
    }

    /// Returns true when the service could not be reached at all.
    #[must_use]
    pub fn is_transport(&self) -> bool {
        matches!(self.kind, ErrorKind::Transport(_))
    }

    /// Returns true when retrying the same request later may succeed.
    ///
    /// This covers transport failures, HTTP 408, 429 and 5xx answers, and the Last.fm error
    /// codes for "service offline", "temporarily unavailable" and "rate limit exceeded".
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match &self.kind {
            ErrorKind::Transport(_) => true,
            ErrorKind::Status { code, .. } => *code == 408 || *code == 429 || *code >= 500,
            ErrorKind::Api { code, .. } => LASTFM_RETRYABLE.contains(code),
            ErrorKind::Parse(_) | ErrorKind::Io(_) | ErrorKind::Invalid(_) => false,
        }
    }

    /// Returns true when the credentials (API key, session, token) were rejected.
    #[must_use]
    pub fn is_auth(&self) -> bool {
        match &self.kind {
            ErrorKind::Status { code, .. } => *code == 401 || *code == 403,
            ErrorKind::Api { code, .. } => LASTFM_AUTH.contains(code),
            _ => false,
        }
    }

    /// Returns true when the service answered 404 Not Found.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self.kind, ErrorKind::Status { code: 404, .. })
    }

    /// Returns true when a local file operation failed.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }

    /// Returns true when the answer could not be parsed.
    #[must_use]
    pub fn is_parse(&self) -> bool {
        matches!(self.kind, ErrorKind::Parse(_))
    }

    /// Returns the HTTP status code, when the server answered with an error status.
    #[must_use]
    pub fn http_status(&self) -> Option<u16> {
        match self.kind {
            ErrorKind::Status { code, .. } => Some(code),
            _ => None,
        }
    }

    /// Returns the service-specific error code, such as a Last.fm error number.
    #[must_use]
    pub fn api_code(&self) -> Option<i64> {
        match self.kind {
            ErrorKind::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind)
            .field("backtrace", &self.backtrace)
            .finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Transport(cause) => write!(f, "the service could not be reached: {cause}")?,
            ErrorKind::Status { code, body } => {
                write!(f, "the service answered with HTTP status {code}")?;
                let body = body.trim();
                if !body.is_empty() {
                    // Error pages can be whole HTML documents; the start is enough to diagnose.
                    let excerpt: String = body.chars().take(200).collect();
                    write!(f, ": {excerpt}")?;
                }
            }
            ErrorKind::Api { code, message } => {
                write!(
                    f,
                    "the service rejected the request (error {code}): {message}"
                )?;
            }
            ErrorKind::Parse(cause) => write!(f, "the answer could not be understood: {cause}")?,
            ErrorKind::Io(cause) => write!(f, "a local file operation failed: {cause}")?,
            ErrorKind::Invalid(cause) => write!(f, "invalid request: {cause}")?,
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
            ErrorKind::Io(cause) => Some(cause),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(cause: std::io::Error) -> Self {
        Self::new(ErrorKind::Io(cause))
    }
}

impl From<serde_json::Error> for Error {
    fn from(cause: serde_json::Error) -> Self {
        Self::parse(cause.to_string())
    }
}

impl From<ureq::Error> for Error {
    fn from(cause: ureq::Error) -> Self {
        match cause {
            ureq::Error::StatusCode(code) => Self::status(code, String::new()),
            ureq::Error::Io(io) => Self::new(ErrorKind::Transport(io.to_string())),
            other => Self::new(ErrorKind::Transport(other.to_string())),
        }
    }
}

impl From<quick_xml::Error> for Error {
    fn from(cause: quick_xml::Error) -> Self {
        Self::parse(cause.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert!(Error::status(503, "").is_retryable());
        assert!(Error::status(429, "").is_retryable());
        assert!(!Error::status(400, "").is_retryable());
        assert!(Error::status(401, "").is_auth());
        assert!(Error::status(404, "").is_not_found());
        assert!(Error::api(16, "busy").is_retryable());
        assert!(Error::api(9, "bad session").is_auth());
        assert!(!Error::api(6, "bad params").is_retryable());
        assert!(Error::new(ErrorKind::Transport("offline".into())).is_transport());
        assert_eq!(Error::api(6, "x").api_code(), Some(6));
        assert_eq!(Error::status(500, "x").http_status(), Some(500));
    }

    #[test]
    fn display_mentions_cause() {
        let text = Error::api(9, "Invalid session key").to_string();
        assert!(text.contains("error 9"));
        assert!(text.contains("Invalid session key"));
    }
}

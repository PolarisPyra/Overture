//! Passwords, tokens and session keys, kept out of `settings.json`.
//!
//! Settings refer to a secret by a [`SecretRef`], a stable name such as
//! `"provider/3f9a…"` or `"scrobble/lastfm"`. [`Secrets`] stores the value
//! under that name in the OS credential store: the Secret Service (GNOME
//! Keyring, `KWallet`) on Linux, the Keychain on macOS and the Credential
//! Manager on Windows.
//!
//! When no credential store is reachable (a headless session, a missing Secret
//! Service daemon) values fall back to a JSON file readable only by the user
//! (mode `0600` on Unix) under the config folder. The file is not encrypted:
//! it protects against other users, not against the user's own processes.
//!
//! Values are returned as [`Secret`], whose `Debug` and `Display` never print
//! the value.

// Rust guideline compliant 2026-10-09

use std::{
    backtrace::Backtrace,
    collections::BTreeMap,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

/// Service name entries are stored under in the OS credential store.
const KEYRING_SERVICE: &str = "overture";

/// The name of a stored secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    /// A reference named `name`, such as `"scrobble/lastfm"`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self(name.to_owned())
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A secret value; formatting it never reveals the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps `value`.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for sending to the service that needs it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("********")
    }
}

#[derive(Debug)]
enum ErrorKind {
    Io(io::Error),
    Corrupt(serde_json::Error),
}

/// Reading or writing a secret failed.
#[derive(Debug)]
pub struct SecretError {
    kind: ErrorKind,
    backtrace: Backtrace,
}

impl SecretError {
    /// Whether the fallback file could not be read or written.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }

    /// Whether the fallback file holds something other than a secrets map.
    #[must_use]
    pub fn is_corrupt(&self) -> bool {
        matches!(self.kind, ErrorKind::Corrupt(_))
    }
}

impl From<io::Error> for SecretError {
    fn from(error: io::Error) -> Self {
        Self {
            kind: ErrorKind::Io(error),
            backtrace: Backtrace::capture(),
        }
    }
}

impl From<serde_json::Error> for SecretError {
    fn from(error: serde_json::Error) -> Self {
        Self {
            kind: ErrorKind::Corrupt(error),
            backtrace: Backtrace::capture(),
        }
    }
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Io(error) => write!(f, "secret store file unavailable: {error}")?,
            ErrorKind::Corrupt(error) => write!(f, "secret store file is corrupt: {error}")?,
        }
        write!(f, "\n{}", self.backtrace)
    }
}

impl std::error::Error for SecretError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(error) => Some(error),
            ErrorKind::Corrupt(error) => Some(error),
        }
    }
}

/// Where secrets are kept: the OS credential store, else a private file.
///
/// Cheap to share behind an `Arc`; operations on one value are serialized.
#[derive(Debug)]
pub struct Secrets {
    /// Credential store service name, or `None` to use the file only.
    service: Option<String>,
    /// The fallback file.
    file: PathBuf,
    /// Serializes read-modify-write cycles of the fallback file.
    lock: Mutex<()>,
}

impl Default for Secrets {
    fn default() -> Self {
        Self::new()
    }
}

impl Secrets {
    /// The OS credential store, falling back to [`crate::secrets_file`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_keyring(KEYRING_SERVICE, crate::paths::secrets_file())
    }

    /// The OS credential store under `service`, falling back to `file`.
    #[must_use]
    pub fn with_keyring(service: &str, file: PathBuf) -> Self {
        Self {
            service: Some(service.to_owned()),
            file,
            lock: Mutex::new(()),
        }
    }

    /// Only the private file at `file`, never the OS credential store.
    ///
    /// For portable installs and tests.
    #[must_use]
    pub fn file_only(file: PathBuf) -> Self {
        Self {
            service: None,
            file,
            lock: Mutex::new(()),
        }
    }

    /// The value stored under `name`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Returns an error when the credential store is unreachable and the
    /// fallback file exists but cannot be read or parsed.
    pub fn get(&self, name: &SecretRef) -> Result<Option<Secret>, SecretError> {
        if let Some(entry) = self.entry(name)
            && let Ok(value) = entry.get_password()
        {
            return Ok(Some(Secret(value)));
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(read_file(&self.file)?.remove(name.as_str()).map(Secret))
    }

    /// Stores `value` under `name`, replacing any previous value.
    ///
    /// # Errors
    ///
    /// Returns an error when the credential store is unreachable and the
    /// fallback file cannot be written.
    pub fn set(&self, name: &SecretRef, value: &str) -> Result<(), SecretError> {
        let stored = self
            .entry(name)
            .is_some_and(|entry| entry.set_password(value).is_ok());
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = read_file(&self.file)?;
        if stored {
            // A stale fallback copy would outlive a later keyring change.
            if map.remove(name.as_str()).is_some() {
                write_file(&self.file, &map)?;
            }
        } else {
            map.insert(name.as_str().to_owned(), value.to_owned());
            write_file(&self.file, &map)?;
        }
        Ok(())
    }

    /// Removes the value stored under `name` from both places.
    ///
    /// # Errors
    ///
    /// Returns an error when the fallback file holds the value but cannot be rewritten.
    pub fn delete(&self, name: &SecretRef) -> Result<(), SecretError> {
        if let Some(entry) = self.entry(name) {
            // Missing entries and unreachable stores both leave nothing to delete there.
            let _ = entry.delete_credential();
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = read_file(&self.file)?;
        if map.remove(name.as_str()).is_some() {
            write_file(&self.file, &map)?;
        }
        Ok(())
    }

    /// The credential store entry for `name`, when a store is configured.
    fn entry(&self, name: &SecretRef) -> Option<keyring::Entry> {
        let service = self.service.as_deref()?;
        keyring::Entry::new(service, name.as_str()).ok()
    }
}

/// The fallback map, empty when the file does not exist.
fn read_file(path: &Path) -> Result<BTreeMap<String, String>, SecretError> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

/// Writes the fallback map atomically with owner-only permissions.
fn write_file(path: &Path, map: &BTreeMap<String, String>) -> Result<(), SecretError> {
    let bytes = serde_json::to_vec_pretty(map)?;
    crate::fsutil::write_private(path, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (Secrets, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "overture-secrets-{name}-{}",
            crate::random::token(6)
        ));
        let file = dir.join("secrets.json");
        (Secrets::file_only(file.clone()), dir)
    }

    #[test]
    fn set_get_delete_round_trip() {
        let (secrets, dir) = store("round");
        let name = SecretRef::new("provider/abc");
        assert_eq!(secrets.get(&name).unwrap(), None);
        secrets.set(&name, "hunter2").unwrap();
        assert_eq!(
            secrets.get(&name).unwrap().as_ref().map(Secret::expose),
            Some("hunter2")
        );
        secrets.set(&name, "changed").unwrap();
        assert_eq!(
            secrets.get(&name).unwrap().as_ref().map(Secret::expose),
            Some("changed")
        );
        secrets.delete(&name).unwrap();
        assert_eq!(secrets.get(&name).unwrap(), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let (secrets, dir) = store("mode");
        secrets.set(&SecretRef::new("x"), "y").unwrap();
        let mode = fs::metadata(dir.join("secrets.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_file_is_reported() {
        let (secrets, dir) = store("corrupt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("secrets.json"), b"not json").unwrap();
        let error = secrets.get(&SecretRef::new("x")).unwrap_err();
        assert!(error.is_corrupt());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn secret_formatting_never_leaks() {
        let value = "552d3454-d0d5-445d-ab9f-ef2ae3a8896a";
        let secret = Secret::new(value);
        assert!(!format!("{secret:?}").contains(value));
        assert!(!format!("{secret}").contains(value));
        assert_eq!(secret.expose(), value);
    }
}

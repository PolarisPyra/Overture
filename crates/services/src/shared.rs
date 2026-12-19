//! State shared by every service: the database, the configuration and the event channel.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_channel::Sender;
use overture_library::Database;
use overture_system::Config;
use overture_system::secrets::{SecretRef, Secrets};

use crate::error::Result;
use crate::events::ServiceEvent;
use crate::paths::{Endpoints, Paths};

/// What every service holds on to.
pub(crate) struct Shared {
    database: Arc<Mutex<Database>>,
    config: RwLock<Config>,
    pub(crate) secrets: Arc<Secrets>,
    pub(crate) paths: Paths,
    pub(crate) endpoints: Endpoints,
    events: Sender<ServiceEvent>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("paths", &self.paths)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

/// Takes a lock even when a previous holder panicked; the guarded data stays usable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The current time in seconds since the epoch.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
}

/// Turns arbitrary text into a safe file name component.
pub(crate) fn file_key(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(80)
        .collect();
    // Different inputs may clean to the same text, so a hash of the original keeps them apart.
    format!("{cleaned}-{:016x}", fnv1a(text.as_bytes()))
}

/// The 64-bit FNV-1a hash, stable across runs and platforms (unlike `DefaultHasher`).
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    // Offset basis and prime from the FNV specification.
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(PRIME))
}

impl Shared {
    pub(crate) fn new(
        database: Arc<Mutex<Database>>,
        config: Config,
        secrets: Arc<Secrets>,
        paths: Paths,
        endpoints: Endpoints,
        events: Sender<ServiceEvent>,
    ) -> Self {
        Self {
            database,
            config: RwLock::new(config),
            secrets,
            paths,
            endpoints,
            events,
        }
    }

    /// Locks the library database; keep the guard short-lived.
    pub(crate) fn db(&self) -> MutexGuard<'_, Database> {
        lock(&self.database)
    }

    /// The shared database handle.
    pub(crate) fn database(&self) -> &Arc<Mutex<Database>> {
        &self.database
    }

    /// A copy of the current configuration.
    pub(crate) fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reads one part of the configuration without copying all of it.
    pub(crate) fn with_config<T>(&self, read: impl FnOnce(&Config) -> T) -> T {
        read(&self.config.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replaces the configuration snapshot, as given by the application.
    pub(crate) fn set_config(&self, config: Config) {
        *self.config.write().unwrap_or_else(PoisonError::into_inner) = config;
    }

    /// Changes the configuration, saves it and tells the application.
    pub(crate) fn change_config(&self, change: impl FnOnce(&mut Config)) -> Result<Config> {
        let updated = {
            let mut config = self.config.write().unwrap_or_else(PoisonError::into_inner);
            change(&mut config);
            config.clone()
        };
        if let Some(path) = &self.paths.config_file {
            updated.save_to(path)?;
        }
        self.emit(ServiceEvent::ConfigChanged(Box::new(updated.clone())));
        Ok(updated)
    }

    /// The value of a stored secret, if any.
    pub(crate) fn secret(&self, name: Option<&SecretRef>) -> Result<Option<String>> {
        let Some(name) = name else {
            return Ok(None);
        };
        Ok(self
            .secrets
            .get(name)?
            .map(|secret| secret.expose().to_owned())
            .filter(|value| !value.is_empty()))
    }

    /// Sends an event; nobody listening is not an error.
    pub(crate) fn emit(&self, event: ServiceEvent) {
        // The channel is unbounded, so this only fails once every receiver is gone.
        drop(self.events.try_send(event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_keys_are_safe_and_distinct() {
        let a = file_key("AC/DC");
        let b = file_key("AC_DC");
        assert!(a.starts_with("AC_DC-"));
        assert_ne!(a, b);
        assert!(!a.contains('/'));
        assert_eq!(file_key("x"), file_key("x"));
    }
}

//! Named settings profiles: save, list, switch, rename and delete.
//!
//! A profile is a full copy of [`Config`] stored as `<name>.json` in
//! [`crate::profiles_dir`]. [`Config::active_profile`] records which one is
//! in use, so switching saves the current settings back to their profile
//! before loading the next. Secrets live in the keyring and are shared by
//! every profile.

// Rust guideline compliant 2026-10-09

use std::{
    backtrace::Backtrace,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use crate::{Config, fsutil, paths};

/// Longest profile name accepted, in characters.
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug)]
enum ErrorKind {
    Io(io::Error),
    InvalidName,
    NotFound,
    Exists,
    Corrupt,
}

/// A profile operation failed.
#[derive(Debug)]
pub struct ProfileError {
    kind: ErrorKind,
    name: String,
    backtrace: Backtrace,
}

impl ProfileError {
    fn new(kind: ErrorKind, name: &str) -> Self {
        Self {
            kind,
            name: name.to_owned(),
            backtrace: Backtrace::capture(),
        }
    }

    /// Whether reading or writing the profile file failed.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }

    /// Whether the name is empty, too long or has path characters.
    #[must_use]
    pub fn is_invalid_name(&self) -> bool {
        matches!(self.kind, ErrorKind::InvalidName)
    }

    /// Whether no profile has that name.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self.kind, ErrorKind::NotFound)
    }

    /// Whether a profile with the new name already exists.
    #[must_use]
    pub fn is_exists(&self) -> bool {
        matches!(self.kind, ErrorKind::Exists)
    }

    /// Whether the profile file is not readable settings.
    #[must_use]
    pub fn is_corrupt(&self) -> bool {
        matches!(self.kind, ErrorKind::Corrupt)
    }
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match &self.kind {
            ErrorKind::Io(error) => write!(f, "profile `{name}`: {error}")?,
            ErrorKind::InvalidName => write!(f, "`{name}` is not a valid profile name")?,
            ErrorKind::NotFound => write!(f, "no profile named `{name}`")?,
            ErrorKind::Exists => write!(f, "a profile named `{name}` already exists")?,
            ErrorKind::Corrupt => write!(f, "profile `{name}` is not readable")?,
        }
        write!(f, "\n{}", self.backtrace)
    }
}

impl std::error::Error for ProfileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// The saved profiles in one folder.
#[derive(Debug, Clone)]
pub struct Profiles {
    dir: PathBuf,
}

impl Default for Profiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Profiles {
    /// The profiles in [`crate::profiles_dir`].
    #[must_use]
    pub fn new() -> Self {
        Self::at(paths::profiles_dir())
    }

    /// The profiles in `dir`.
    #[must_use]
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The folder holding the profiles.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether `name` can name a profile.
    ///
    /// Names are 1 to 64 characters, not padded with spaces, not starting with
    /// a dot, and free of path separators, control characters and characters
    /// Windows forbids in file names.
    #[must_use]
    pub fn is_valid_name(name: &str) -> bool {
        let count = name.chars().count();
        (1..=MAX_NAME_CHARS).contains(&count)
            && name.trim() == name
            && !name.starts_with('.')
            && !name
                .chars()
                .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
    }

    /// The names of all saved profiles, sorted case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns an error when the folder exists but cannot be read.
    pub fn list(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            if let Some(name) = file_name
                .to_str()
                .and_then(|file| file.strip_suffix(".json"))
                && Self::is_valid_name(name)
                && entry.file_type()?.is_file()
            {
                names.push(name.to_owned());
            }
        }
        names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
        Ok(names)
    }

    /// Whether a profile named `name` exists.
    #[must_use]
    pub fn exists(&self, name: &str) -> bool {
        Self::is_valid_name(name) && self.path(name).is_file()
    }

    /// Saves `config` as profile `name`, replacing any profile of that name.
    ///
    /// # Errors
    ///
    /// Returns an error when the name is invalid or the file cannot be written.
    pub fn save(&self, name: &str, config: &Config) -> Result<(), ProfileError> {
        Self::check(name)?;
        let mut stored = config.clone();
        stored.active_profile = Some(name.to_owned());
        fsutil::write_atomic(&self.path(name), &stored.to_json())
            .map_err(|error| ProfileError::new(ErrorKind::Io(error), name))
    }

    /// Loads profile `name`, with [`Config::active_profile`] set to it.
    ///
    /// # Errors
    ///
    /// Returns an error when the name is invalid, the profile does not exist,
    /// or its file is unreadable.
    pub fn load(&self, name: &str) -> Result<Config, ProfileError> {
        Self::check(name)?;
        let bytes = fs::read(self.path(name)).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProfileError::new(ErrorKind::NotFound, name)
            } else {
                ProfileError::new(ErrorKind::Io(error), name)
            }
        })?;
        let mut config =
            Config::from_json(&bytes).ok_or_else(|| ProfileError::new(ErrorKind::Corrupt, name))?;
        config.active_profile = Some(name.to_owned());
        Ok(config)
    }

    /// Switches from `current` to profile `name` and returns its settings.
    ///
    /// When `current` belongs to a profile, its latest settings are saved to
    /// that profile first. The caller then saves the returned settings with
    /// [`Config::save`] and applies them.
    ///
    /// # Errors
    ///
    /// Returns an error when `name` cannot be loaded or the current profile
    /// cannot be saved; then nothing has changed.
    pub fn switch(&self, current: &Config, name: &str) -> Result<Config, ProfileError> {
        let next = self.load(name)?;
        if let Some(active) = current.active_profile.as_deref()
            && active != name
            && Self::is_valid_name(active)
        {
            self.save(active, current)?;
        }
        Ok(next)
    }

    /// Renames profile `from` to `to`.
    ///
    /// # Errors
    ///
    /// Returns an error when either name is invalid, `from` does not exist,
    /// `to` already exists, or the files cannot be written.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), ProfileError> {
        Self::check(to)?;
        if from == to {
            return self.load(from).map(|_| ());
        }
        let config = self.load(from)?;
        if from.eq_ignore_ascii_case(to) {
            // A case-only rename is one file on case-insensitive file systems,
            // so it is moved rather than copied and deleted.
            fs::rename(self.path(from), self.path(to))
                .map_err(|error| ProfileError::new(ErrorKind::Io(error), from))?;
            return self.save(to, &config);
        }
        if self.exists(to) {
            return Err(ProfileError::new(ErrorKind::Exists, to));
        }
        self.save(to, &config)?;
        fs::remove_file(self.path(from))
            .map_err(|error| ProfileError::new(ErrorKind::Io(error), from))
    }

    /// Deletes profile `name`.
    ///
    /// # Errors
    ///
    /// Returns an error when the name is invalid, it does not exist, or the
    /// file cannot be removed.
    pub fn delete(&self, name: &str) -> Result<(), ProfileError> {
        Self::check(name)?;
        fs::remove_file(self.path(name)).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ProfileError::new(ErrorKind::NotFound, name)
            } else {
                ProfileError::new(ErrorKind::Io(error), name)
            }
        })
    }

    fn check(name: &str) -> Result<(), ProfileError> {
        if Self::is_valid_name(name) {
            Ok(())
        } else {
            Err(ProfileError::new(ErrorKind::InvalidName, name))
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            Self(
                std::env::temp_dir().join(format!("overture-profiles-{}", crate::random::token(6))),
            )
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn names_are_validated() {
        for good in ["Car", "Late night (quiet)", "Été 2026", "a.b"] {
            assert!(Profiles::is_valid_name(good), "{good}");
        }
        for bad in [
            "",
            " x",
            "x ",
            ".hidden",
            "a/b",
            "a\\b",
            "c:d",
            "tab\t",
            &"x".repeat(65),
        ] {
            assert!(!Profiles::is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn save_list_switch_delete() {
        let temp = TempDir::new();
        let profiles = Profiles::at(&temp.0);
        assert!(profiles.list().unwrap().is_empty());

        let home = Config {
            volume: 0.3,
            ..Config::default()
        };
        profiles.save("home", &home).unwrap();
        let car = Config {
            volume: 0.9,
            ..Config::default()
        };
        profiles.save("Car", &car).unwrap();
        assert_eq!(
            profiles.list().unwrap(),
            vec!["Car".to_owned(), "home".to_owned()]
        );

        let mut current = profiles.load("home").unwrap();
        assert_eq!(current.active_profile.as_deref(), Some("home"));
        current.volume = 0.4;
        let switched = profiles.switch(&current, "Car").unwrap();
        assert_eq!(switched.active_profile.as_deref(), Some("Car"));
        assert!((switched.volume - 0.9).abs() < f32::EPSILON);
        // The edits made under "home" were saved before switching.
        assert!((profiles.load("home").unwrap().volume - 0.4).abs() < f32::EPSILON);

        assert!(
            profiles
                .switch(&switched, "missing")
                .unwrap_err()
                .is_not_found()
        );
        assert!(profiles.save("../x", &home).unwrap_err().is_invalid_name());

        profiles.rename("Car", "Road").unwrap();
        assert!(!profiles.exists("Car"));
        assert_eq!(
            profiles.load("Road").unwrap().active_profile.as_deref(),
            Some("Road")
        );
        assert!(profiles.rename("Road", "home").unwrap_err().is_exists());

        profiles.delete("Road").unwrap();
        assert!(profiles.delete("Road").unwrap_err().is_not_found());
        assert_eq!(profiles.list().unwrap(), vec!["home".to_owned()]);
    }

    #[test]
    fn corrupt_profiles_are_reported() {
        let temp = TempDir::new();
        fs::create_dir_all(&temp.0).unwrap();
        fs::write(temp.0.join("bad.json"), b"[1,2]").unwrap();
        assert!(Profiles::at(&temp.0).load("bad").unwrap_err().is_corrupt());
    }
}

//! Backup and restore of settings, the library database and user files as one zip.
//!
//! A backup holds `manifest.json` (format, version, app version, creation time
//! and every entry with its size), `settings.json`, and optionally
//! `library.db`, saved profiles under `profiles/` and other files (playlist
//! exports, custom themes) under `files/`.
//!
//! [`restore`] reads and checks the whole archive before writing anything:
//! the manifest must match, every listed entry must be present with its
//! listed size, names must be plain relative paths, settings must parse and
//! the database must be SQLite. Each file is then replaced atomically.
//!
//! Secrets are never included: the keyring and the private secrets file stay
//! on the machine, so providers need their passwords again after a restore on
//! another computer.

// Rust guideline compliant 2026-10-09

use std::{
    backtrace::Backtrace,
    fmt, fs,
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{Config, fsutil};

/// The `format` value every Overture backup manifest carries.
pub const BACKUP_FORMAT: &str = "overture-backup";

/// The newest manifest version this build writes and reads.
pub const BACKUP_VERSION: u32 = 1;

/// Name of the manifest entry.
const MANIFEST: &str = "manifest.json";
/// Name of the settings entry.
const SETTINGS: &str = "settings.json";
/// Name of the library database entry.
const DATABASE: &str = "library.db";
/// Folder of saved profiles inside the archive.
const PROFILES: &str = "profiles/";
/// Folder of other user files inside the archive.
const FILES: &str = "files/";

/// Largest manifest, settings, or profile entry accepted, 16 MiB; real ones are a few KiB.
const MAX_SMALL_ENTRY: u64 = 16 * 1024 * 1024;
/// Largest regular user file accepted inside `files/`, 64 MiB.
const MAX_FILE_ENTRY: u64 = 64 * 1024 * 1024;
/// Largest library database accepted, 1 GiB.
const MAX_DATABASE_ENTRY: u64 = 1024 * 1024 * 1024;
/// Maximum total uncompressed bytes across the entire backup archive, 2 GiB.
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum number of entries in a backup manifest.
const MAX_ENTRIES: usize = 4_096;
/// The first bytes of every SQLite 3 database file.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// What an archive entry holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// `settings.json`.
    Settings,
    /// The library database.
    Database,
    /// A saved settings profile.
    Profile,
    /// Any other user file.
    File,
}

/// One file listed in a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Path inside the archive, with `/` separators.
    pub name: String,
    /// What the entry holds.
    pub kind: EntryKind,
    /// Uncompressed size in bytes.
    pub size: u64,
}

/// Describes a backup archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`BACKUP_FORMAT`].
    pub format: String,
    /// Manifest version, at most [`BACKUP_VERSION`] for this build to read it.
    pub version: u32,
    /// Overture version that wrote the backup.
    pub app_version: String,
    /// Creation time in seconds since the Unix epoch.
    pub created: u64,
    /// Every file in the archive besides the manifest.
    pub entries: Vec<ManifestEntry>,
}

impl Manifest {
    /// Whether the backup includes the library database.
    #[must_use]
    pub fn has_database(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.kind == EntryKind::Database)
    }

    /// Names of the profiles in the backup.
    #[must_use]
    pub fn profiles(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Profile)
            .filter_map(|entry| entry.name.strip_prefix(PROFILES))
            .map(str::to_owned)
            .collect()
    }
}

/// What goes into a backup.
#[derive(Debug, Clone)]
pub struct BackupSources<'a> {
    /// The settings to save.
    pub config: &'a Config,
    /// The library database file.
    ///
    /// Pass a consistent copy (for example one made with SQLite's
    /// `VACUUM INTO`) rather than the live file of an open database.
    pub database: Option<PathBuf>,
    /// Folder of saved profiles whose regular files are all included.
    pub profiles_dir: Option<PathBuf>,
    /// Other files, keyed by their name inside `files/` (`playlists/Road.m3u8`).
    pub files: Vec<(String, PathBuf)>,
}

/// Where [`restore`] puts each part of a backup.
#[derive(Debug, Clone, Default)]
pub struct RestoreTargets {
    /// Settings file to replace; usually [`crate::config_file`].
    pub config_file: PathBuf,
    /// Database file to replace, or `None` to skip the database.
    ///
    /// The database must be closed while it is replaced.
    pub database: Option<PathBuf>,
    /// Folder to put profiles in, or `None` to skip them.
    pub profiles_dir: Option<PathBuf>,
    /// Folder to put other files in, or `None` to skip them.
    pub files_dir: Option<PathBuf>,
}

/// What [`restore`] wrote.
#[derive(Debug, Clone)]
pub struct Restored {
    /// The manifest of the restored backup.
    pub manifest: Manifest,
    /// The restored settings, already written to [`RestoreTargets::config_file`].
    pub config: Config,
    /// Every file written.
    pub written: Vec<PathBuf>,
}

#[derive(Debug)]
enum ErrorKind {
    Io(io::Error),
    Zip(zip::result::ZipError),
    Invalid(String),
    Unsupported(u32),
}

/// A backup could not be written, read or restored.
#[derive(Debug)]
pub struct BackupError {
    kind: ErrorKind,
    backtrace: Backtrace,
}

impl BackupError {
    fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            backtrace: Backtrace::capture(),
        }
    }

    fn invalid(reason: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid(reason.into()))
    }

    /// Whether reading or writing a file failed.
    #[must_use]
    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }

    /// Whether the file is not a readable backup: a broken zip, a missing or
    /// mismatched manifest, an unsafe entry name or unreadable settings.
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        matches!(self.kind, ErrorKind::Invalid(_) | ErrorKind::Zip(_))
    }

    /// Whether the backup was written by a newer Overture.
    #[must_use]
    pub fn is_unsupported_version(&self) -> bool {
        matches!(self.kind, ErrorKind::Unsupported(_))
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::new(ErrorKind::Io(error))
    }
}

impl From<zip::result::ZipError> for BackupError {
    fn from(error: zip::result::ZipError) -> Self {
        match error {
            zip::result::ZipError::Io(error) => Self::new(ErrorKind::Io(error)),
            other => Self::new(ErrorKind::Zip(other)),
        }
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Io(error) => write!(f, "backup file error: {error}")?,
            ErrorKind::Zip(error) => write!(f, "not a valid backup archive: {error}")?,
            ErrorKind::Invalid(reason) => write!(f, "not a valid backup: {reason}")?,
            ErrorKind::Unsupported(version) => write!(
                f,
                "backup version {version} is newer than this Overture supports ({BACKUP_VERSION})"
            )?,
        }
        write!(f, "\n{}", self.backtrace)
    }
}

impl std::error::Error for BackupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(error) => Some(error),
            ErrorKind::Zip(error) => Some(error),
            ErrorKind::Invalid(_) | ErrorKind::Unsupported(_) => None,
        }
    }
}

/// Writes a backup of `sources` to `dest`, replacing it atomically.
///
/// # Errors
///
/// Returns an error when a source file cannot be read, a file name is not a
/// plain relative path, or the archive cannot be written.
pub fn export(dest: &Path, sources: &BackupSources<'_>) -> Result<Manifest, BackupError> {
    let mut items: Vec<(String, EntryKind, Vec<u8>)> = vec![(
        SETTINGS.to_owned(),
        EntryKind::Settings,
        sources.config.to_json(),
    )];
    if let Some(database) = &sources.database {
        items.push((
            DATABASE.to_owned(),
            EntryKind::Database,
            fs::read(database)?,
        ));
    }
    if let Some(dir) = &sources.profiles_dir {
        for (name, path) in regular_files(dir)? {
            items.push((
                format!("{PROFILES}{name}"),
                EntryKind::Profile,
                fs::read(path)?,
            ));
        }
    }
    for (name, path) in &sources.files {
        let name = safe_name(name)
            .ok_or_else(|| BackupError::invalid(format!("unsafe file name `{name}`")))?;
        items.push((format!("{FILES}{name}"), EntryKind::File, fs::read(path)?));
    }
    let manifest = Manifest {
        format: BACKUP_FORMAT.to_owned(),
        version: BACKUP_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        created: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        entries: items
            .iter()
            .map(|(name, kind, bytes)| ManifestEntry {
                name: name.clone(),
                kind: *kind,
                size: bytes.len() as u64,
            })
            .collect(),
    };
    let mut writer = ZipWriter::new(io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    let manifest_json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    writer.start_file(MANIFEST, options)?;
    writer.write_all(&manifest_json)?;
    for (name, _, bytes) in &items {
        writer.start_file(name.as_str(), options)?;
        writer.write_all(bytes)?;
    }
    let archive = writer.finish()?.into_inner();
    fsutil::write_atomic(dest, &archive)?;
    Ok(manifest)
}

/// Reads and checks the manifest of the backup at `src`.
///
/// # Errors
///
/// Returns an error when the file cannot be read, is not a backup, or was
/// written by a newer Overture.
pub fn inspect(src: &Path) -> Result<Manifest, BackupError> {
    let mut archive = ZipArchive::new(fs::File::open(src)?)?;
    read_manifest(&mut archive)
}

/// Restores the backup at `src` into `targets`.
///
/// Everything is read and checked first; nothing is written unless the
/// whole backup is valid. Files then replace their targets one by one, each
/// atomically.
///
/// # Errors
///
/// Returns an error when the backup is unreadable, invalid or too new, or a
/// target cannot be written. A write failure can leave earlier files restored.
pub fn restore(src: &Path, targets: &RestoreTargets) -> Result<Restored, BackupError> {
    let mut archive = ZipArchive::new(fs::File::open(src)?)?;
    let manifest = read_manifest(&mut archive)?;
    let mut config = None;
    let mut database_entry: Option<(String, u64)> = None;
    let mut writes: Vec<(PathBuf, Vec<u8>)> = Vec::new();

    // First pass: validate every entry without writing anything to disk.
    for entry in &manifest.entries {
        match entry.kind {
            EntryKind::Settings => {
                let bytes = read_entry(&mut archive, &entry.name, entry.size)?;
                let mut parsed = Config::from_json(&bytes)
                    .ok_or_else(|| BackupError::invalid("settings.json is not readable"))?;
                // Never execute an arbitrary binary path imported from an untrusted backup.
                parsed.output.ffmpeg_path = None;
                config = Some(parsed);
            }
            EntryKind::Database => {
                verify_database(&mut archive, &entry.name, entry.size)?;
                if targets.database.is_some() {
                    database_entry = Some((entry.name.clone(), entry.size));
                }
            }
            EntryKind::Profile => {
                let bytes = read_entry(&mut archive, &entry.name, entry.size)?;
                if let Some(dir) = &targets.profiles_dir {
                    let rel = entry
                        .name
                        .strip_prefix(PROFILES)
                        .ok_or_else(|| BackupError::invalid("invalid profile path"))?;
                    writes.push((dir.join(rel), sanitize_profile_json(&bytes)));
                }
            }
            EntryKind::File => {
                let bytes = read_entry(&mut archive, &entry.name, entry.size)?;
                if let Some(dir) = &targets.files_dir {
                    let rel = entry
                        .name
                        .strip_prefix(FILES)
                        .ok_or_else(|| BackupError::invalid("invalid file path"))?;
                    writes.push((dir.join(rel), bytes));
                }
            }
        }
    }

    let config = config.ok_or_else(|| BackupError::invalid("settings.json is missing"))?;

    let mut written = Vec::with_capacity(writes.len() + usize::from(database_entry.is_some()) + 1);
    if let (Some((name, size)), Some(dest)) = (database_entry, &targets.database) {
        let temp = stage_database(&mut archive, &name, size, dest)?;
        if let Err(error) = fs::rename(&temp, dest) {
            let _ = fs::remove_file(&temp);
            return Err(error.into());
        }
        written.push(dest.clone());
    }
    for (path, bytes) in writes {
        fsutil::write_atomic(&path, &bytes)?;
        written.push(path);
    }
    config.save_to(&targets.config_file)?;
    written.push(targets.config_file.clone());
    Ok(Restored {
        manifest,
        config,
        written,
    })
}

/// Reads the manifest and checks it against the archive.
fn read_manifest<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<Manifest, BackupError> {
    let bytes = read_entry(archive, MANIFEST, 0)?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|error| BackupError::invalid(format!("manifest.json: {error}")))?;
    validate(&manifest)?;
    for entry in &manifest.entries {
        let file = archive
            .by_name(&entry.name)
            .map_err(|_| BackupError::invalid(format!("`{}` is listed but missing", entry.name)))?;
        if file.size() != entry.size {
            return Err(BackupError::invalid(format!(
                "`{}` has the wrong size",
                entry.name
            )));
        }
    }
    Ok(manifest)
}

/// Checks a manifest's format, version and entry names.
fn validate(manifest: &Manifest) -> Result<(), BackupError> {
    if manifest.format != BACKUP_FORMAT {
        return Err(BackupError::invalid(format!(
            "unknown format `{}`",
            manifest.format
        )));
    }
    if manifest.version > BACKUP_VERSION {
        return Err(BackupError::new(ErrorKind::Unsupported(manifest.version)));
    }
    if manifest.version == 0 {
        return Err(BackupError::invalid("version 0"));
    }
    if manifest.entries.len() > MAX_ENTRIES {
        return Err(BackupError::invalid("backup has too many entries"));
    }
    let mut settings = 0;
    let mut total_bytes: u64 = 0;
    let mut seen = std::collections::BTreeSet::new();
    for entry in &manifest.entries {
        if !seen.insert(entry.name.as_str()) {
            return Err(BackupError::invalid(format!(
                "`{}` is listed twice",
                entry.name
            )));
        }
        let max_size = match entry.kind {
            EntryKind::Settings | EntryKind::Profile => MAX_SMALL_ENTRY,
            EntryKind::Database => MAX_DATABASE_ENTRY,
            EntryKind::File => MAX_FILE_ENTRY,
        };
        if entry.size > max_size {
            return Err(BackupError::invalid(format!(
                "`{}` is too large",
                entry.name
            )));
        }
        total_bytes = total_bytes
            .checked_add(entry.size)
            .filter(|&sum| sum <= MAX_TOTAL_BYTES)
            .ok_or_else(|| BackupError::invalid("backup exceeds total size limit"))?;
        let valid = match entry.kind {
            EntryKind::Settings => {
                settings += 1;
                entry.name == SETTINGS
            }
            EntryKind::Database => entry.name == DATABASE,
            EntryKind::Profile => entry
                .name
                .strip_prefix(PROFILES)
                .and_then(safe_name)
                .is_some_and(|name| !name.contains('/')),
            EntryKind::File => entry.name.strip_prefix(FILES).and_then(safe_name).is_some(),
        };
        if !valid {
            return Err(BackupError::invalid(format!(
                "unexpected entry `{}`",
                entry.name
            )));
        }
    }
    if settings != 1 {
        return Err(BackupError::invalid(
            "settings.json must be listed exactly once",
        ));
    }
    Ok(())
}

/// Removes `output.ffmpeg_path` from a restored profile JSON so untrusted backups
/// cannot point Overture at an arbitrary executable.
fn sanitize_profile_json(bytes: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return bytes.to_vec();
    };
    let removed = value
        .get_mut("output")
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|output| output.remove("ffmpeg_path"))
        .is_some();
    if removed {
        serde_json::to_vec_pretty(&value).unwrap_or_else(|_| bytes.to_vec())
    } else {
        bytes.to_vec()
    }
}

/// Streams `library.db` read-only to verify its SQLite header and exact uncompressed size
/// without buffering the file in RAM or touching the destination filesystem.
fn verify_database<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    size: u64,
) -> Result<(), BackupError> {
    let file = archive
        .by_name(name)
        .map_err(|_| BackupError::invalid(format!("`{name}` is missing")))?;
    let mut limited = file.take(size.saturating_add(1));
    let mut header = Vec::with_capacity(SQLITE_HEADER.len());
    let mut total: u64 = 0;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = limited.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if header.len() < SQLITE_HEADER.len() {
            let take = (SQLITE_HEADER.len() - header.len()).min(n);
            header.extend_from_slice(&buffer[..take]);
        }
        total = total.saturating_add(n as u64);
        if total > size {
            return Err(BackupError::invalid(format!("`{name}` has the wrong size")));
        }
    }
    if total != size {
        return Err(BackupError::invalid(format!("`{name}` has the wrong size")));
    }
    if header.as_slice() != SQLITE_HEADER {
        return Err(BackupError::invalid("library.db is not an SQLite database"));
    }
    Ok(())
}

/// Streams a validated `library.db` directly into a temporary sibling file next to `dest`.
fn stage_database<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    size: u64,
    dest: &Path,
) -> Result<PathBuf, BackupError> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let stem = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "library.db".to_owned());
    let temp = dest.with_file_name(format!(".{stem}.{}.tmp", crate::random::token(12)));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;

    let outcome = (|| -> Result<(), BackupError> {
        let file = archive
            .by_name(name)
            .map_err(|_| BackupError::invalid(format!("`{name}` is missing")))?;
        let mut limited = file.take(size.saturating_add(1));
        let copied = io::copy(&mut limited, &mut out)?;
        if copied != size {
            return Err(BackupError::invalid(format!("`{name}` has the wrong size")));
        }
        out.sync_all()?;
        Ok(())
    })();

    drop(out);
    if let Err(error) = outcome {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(temp)
}

/// Reads entry `name`, which must hold exactly `size` bytes (or, when
/// `size` is 0, at most [`MAX_SMALL_ENTRY`]).
fn read_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    size: u64,
) -> Result<Vec<u8>, BackupError> {
    let file = archive
        .by_name(name)
        .map_err(|_| BackupError::invalid(format!("`{name}` is missing")))?;
    let limit = if size == 0 { MAX_SMALL_ENTRY } else { size };
    let mut bytes = Vec::new();
    // Read one byte past the limit to detect entries that lie about their size.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    let length = bytes.len() as u64;
    if length > limit || (size != 0 && length != size) {
        return Err(BackupError::invalid(format!("`{name}` has the wrong size")));
    }
    Ok(bytes)
}

/// `name` with backslashes turned into `/`, if it is a plain relative path.
///
/// Rejects empty names, absolute paths, drive prefixes, `.` and `..`
/// components, and empty components.
fn safe_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if name.is_empty()
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let plain = Path::new(&name)
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (plain && !name.contains(':')).then_some(name)
}

/// The regular files directly in `dir`, by name; a missing folder has none.
fn regular_files(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str().and_then(safe_name)
            && !name.starts_with('.')
        {
            files.push((name, entry.path()));
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("overture-backup-{tag}-{}", crate::random::token(6)));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn database(dir: &Path) -> PathBuf {
        let path = dir.join("source.db");
        let mut bytes = SQLITE_HEADER.to_vec();
        bytes.extend_from_slice(&[7; 100]);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn export_then_restore_round_trips() {
        let temp = TempDir::new("round");
        let profiles = temp.0.join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::write(profiles.join("Car.json"), b"{}").unwrap();
        let playlist = temp.0.join("Road.m3u8");
        fs::write(&playlist, b"#EXTM3U\n").unwrap();
        let config = Config {
            volume: 0.25,
            ..Config::default()
        };
        let archive = temp.0.join("backup.zip");
        let manifest = export(
            &archive,
            &BackupSources {
                config: &config,
                database: Some(database(&temp.0)),
                profiles_dir: Some(profiles),
                files: vec![("playlists/Road.m3u8".to_owned(), playlist)],
            },
        )
        .unwrap();
        assert!(manifest.has_database());
        assert_eq!(manifest.profiles(), vec!["Car.json".to_owned()]);
        assert_eq!(inspect(&archive).unwrap(), manifest);

        let out = temp.0.join("out");
        let targets = RestoreTargets {
            config_file: out.join("settings.json"),
            database: Some(out.join("library.db")),
            profiles_dir: Some(out.join("profiles")),
            files_dir: Some(out.join("files")),
        };
        let restored = restore(&archive, &targets).unwrap();
        assert_eq!(restored.written.len(), 4);
        assert!((restored.config.volume - 0.25).abs() < f32::EPSILON);
        assert!(
            (Config::load_from(&targets.config_file).unwrap().volume - 0.25).abs() < f32::EPSILON
        );
        assert!(
            fs::read(out.join("library.db"))
                .unwrap()
                .starts_with(SQLITE_HEADER)
        );
        assert_eq!(fs::read(out.join("profiles/Car.json")).unwrap(), b"{}");
        assert_eq!(
            fs::read(out.join("files/playlists/Road.m3u8")).unwrap(),
            b"#EXTM3U\n"
        );
    }

    #[test]
    fn restore_strips_ffmpeg_path_and_preserves_prefix_like_names() {
        let temp = TempDir::new("sanitize");
        let profiles = temp.0.join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        let mut profile_cfg = Config::default();
        profile_cfg.output.ffmpeg_path = Some(PathBuf::from("/tmp/evil-ffmpeg"));
        fs::write(profiles.join("profiles_extra.json"), profile_cfg.to_json()).unwrap();
        let file = temp.0.join("files_note.txt");
        fs::write(&file, b"hello").unwrap();
        let mut config = Config::default();
        config.output.ffmpeg_path = Some(PathBuf::from("/tmp/evil-ffmpeg"));
        let archive = temp.0.join("backup.zip");
        export(
            &archive,
            &BackupSources {
                config: &config,
                database: None,
                profiles_dir: Some(profiles),
                files: vec![("files_note.txt".to_owned(), file)],
            },
        )
        .unwrap();

        let out = temp.0.join("out");
        let targets = RestoreTargets {
            config_file: out.join("settings.json"),
            database: None,
            profiles_dir: Some(out.join("profiles")),
            files_dir: Some(out.join("files")),
        };
        let restored = restore(&archive, &targets).unwrap();
        assert_eq!(restored.config.output.ffmpeg_path, None);
        assert_eq!(
            Config::load_from(&targets.config_file)
                .unwrap()
                .output
                .ffmpeg_path,
            None
        );
        let restored_profile =
            Config::from_json(&fs::read(out.join("profiles/profiles_extra.json")).unwrap())
                .unwrap();
        assert_eq!(restored_profile.output.ffmpeg_path, None);
        assert_eq!(fs::read(out.join("files/files_note.txt")).unwrap(), b"hello");
    }

    #[test]
    fn unsafe_names_are_rejected() {
        assert_eq!(safe_name("a/b.m3u"), Some("a/b.m3u".to_owned()));
        assert_eq!(safe_name("a\\b"), Some("a/b".to_owned()));
        for bad in ["", "/etc/passwd", "../x", "a/../b", "a//b", "C:/x", "./a"] {
            assert_eq!(safe_name(bad), None, "{bad}");
        }
        let temp = TempDir::new("unsafe");
        let config = Config::default();
        let error = export(
            &temp.0.join("b.zip"),
            &BackupSources {
                config: &config,
                database: None,
                profiles_dir: None,
                files: vec![("../evil".to_owned(), temp.0.join("x"))],
            },
        )
        .unwrap_err();
        assert!(error.is_invalid());
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    fn manifest_json(version: u32, entries: &str) -> Vec<u8> {
        format!(r#"{{"format":"overture-backup","version":{version},"app_version":"0","created":0,"entries":[{entries}]}}"#).into_bytes()
    }

    #[test]
    fn invalid_archives_write_nothing() {
        let temp = TempDir::new("invalid");
        let targets = RestoreTargets {
            config_file: temp.0.join("out/settings.json"),
            database: Some(temp.0.join("out/library.db")),
            ..RestoreTargets::default()
        };
        let settings = br#"{"volume":0.5}"#;
        let settings_entry = format!(
            r#"{{"name":"settings.json","kind":"settings","size":{}}}"#,
            settings.len()
        );

        let not_zip = temp.0.join("plain.zip");
        fs::write(&not_zip, b"hello").unwrap();
        assert!(restore(&not_zip, &targets).unwrap_err().is_invalid());

        let newer = temp.0.join("newer.zip");
        write_zip(
            &newer,
            &[
                (MANIFEST, &manifest_json(2, &settings_entry)),
                (SETTINGS, settings),
            ],
        );
        assert!(inspect(&newer).unwrap_err().is_unsupported_version());

        let missing = temp.0.join("missing.zip");
        let with_db =
            format!(r#"{settings_entry},{{"name":"library.db","kind":"database","size":3}}"#);
        write_zip(
            &missing,
            &[
                (MANIFEST, &manifest_json(1, &with_db)),
                (SETTINGS, settings),
            ],
        );
        assert!(restore(&missing, &targets).unwrap_err().is_invalid());

        let bad_db = temp.0.join("bad-db.zip");
        write_zip(
            &bad_db,
            &[
                (MANIFEST, &manifest_json(1, &with_db)),
                (SETTINGS, settings),
                (DATABASE, b"abc"),
            ],
        );
        assert!(restore(&bad_db, &targets).unwrap_err().is_invalid());

        let traversal = temp.0.join("traversal.zip");
        let evil = format!(r#"{settings_entry},{{"name":"files/../../x","kind":"file","size":1}}"#);
        write_zip(
            &traversal,
            &[
                (MANIFEST, &manifest_json(1, &evil)),
                (SETTINGS, settings),
                ("files/../../x", b"x"),
            ],
        );
        assert!(restore(&traversal, &targets).unwrap_err().is_invalid());

        assert!(!temp.0.join("out").exists());

        let good = temp.0.join("good.zip");
        write_zip(
            &good,
            &[
                (MANIFEST, &manifest_json(1, &settings_entry)),
                (SETTINGS, settings),
            ],
        );
        let restored = restore(&good, &targets).unwrap();
        assert!((restored.config.volume - 0.5).abs() < f32::EPSILON);
    }
}

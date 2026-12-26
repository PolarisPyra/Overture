//! Keeps Overture up to date from its GitHub releases.
//!
//! Every push to main publishes a release tagged with its version, `YY.M.N`:
//! the two-digit year, the month, and a count that starts at 0 each month.
//! Each release carries one executable per platform. [`check`] asks GitHub
//! for the latest release and returns it when it is newer than this build;
//! [`install`] downloads this platform's executable, checks it against the
//! SHA-256 digest GitHub lists for it, and puts it in place of the running
//! one, which takes effect at the next start.
//!
//! A development build, version `0.0.0`, never checks on its own; it still
//! updates when asked.

// Rust guideline compliant 2026-10-09

use std::{
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// The version of this build, set by the release workflow.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The page listing every release.
pub const RELEASES_URL: &str = "https://github.com/PolarisPyra/Overture/releases";

/// The API answer describing the newest release.
const LATEST_URL: &str = "https://api.github.com/repos/PolarisPyra/Overture/releases/latest";

/// The version a build from a checkout carries.
const DEVELOPMENT: &str = "0.0.0";

/// Largest executable accepted, 512 MiB; a release build is far smaller.
const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

/// Largest release description accepted from the API, 4 MiB.
const MAX_DESCRIPTION: u64 = 4 * 1024 * 1024;

/// Bytes read from the network between progress reports, 256 KiB.
const CHUNK: usize = 256 * 1024;

/// The name of this platform's executable among a release's files.
const ASSET: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("overture-linux-x64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("overture-macos-arm64")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("overture-windows-x64.exe")
} else {
    None
};

/// Allowed HTTPS hosts for GitHub release asset downloads.
const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// A release newer than this build, with this platform's executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Its version, as `26.12.3`.
    pub version: String,
    /// Where its notes are shown.
    pub page: String,
    /// Size of the executable in bytes.
    pub size: u64,
    url: String,
    sha256: String,
}

/// Why checking or installing failed.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// GitHub could not be reached or answered with an error.
    #[error("Could not reach GitHub: {0}")]
    Network(String),
    /// The latest release has no executable for this system.
    #[error("There is no Overture download for this system")]
    Unsupported,
    /// The download does not match the digest the release lists.
    #[error("The download was damaged; try again")]
    Checksum,
    /// The executable could not be written or replaced.
    #[error("Could not install the update: {0}")]
    Io(#[from] io::Error),
}

impl From<ureq::Error> for UpdateError {
    fn from(error: ureq::Error) -> Self {
        Self::Network(error.to_string())
    }
}

/// Whether this is a build from a checkout rather than a release.
#[must_use]
pub fn is_development() -> bool {
    VERSION == DEVELOPMENT
}

/// Returns the latest release when it is newer than this build.
///
/// # Errors
///
/// Fails when GitHub cannot be reached, answers with something unexpected,
/// or the release has no executable for this system.
pub fn check() -> Result<Option<Release>, UpdateError> {
    let text = ureq::get(LATEST_URL)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Overture")
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_DESCRIPTION)
        .read_to_string()?;
    let latest: Latest =
        serde_json::from_str(&text).map_err(|error| UpdateError::Network(error.to_string()))?;
    let version = latest.tag_name.trim_start_matches('v').to_owned();
    if !newer(&version, VERSION) {
        return Ok(None);
    }
    let name = ASSET.ok_or(UpdateError::Unsupported)?;
    let asset = latest
        .assets
        .into_iter()
        .find(|asset| asset.name == name)
        .ok_or(UpdateError::Unsupported)?;
    if !is_valid_download_url(&asset.browser_download_url) {
        return Err(UpdateError::Network(
            "release asset URL is not an allowed GitHub host".into(),
        ));
    }
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
        .filter(|digest| is_valid_sha256(digest))
        .ok_or(UpdateError::Checksum)?;
    let page = if latest.html_url.starts_with("https://github.com/") {
        latest.html_url
    } else {
        RELEASES_URL.to_owned()
    };
    Ok(Some(Release {
        version,
        page,
        size: asset.size,
        url: asset.browser_download_url,
        sha256,
    }))
}

/// Downloads `release` and puts it in place of the running executable.
///
/// `progress` hears the bytes received so far and the total. Returns the
/// path of the executable to start, captured before the swap because the
/// running one's path can read as deleted afterwards on Linux.
///
/// # Errors
///
/// Fails when the download fails or is damaged, or the executable cannot be
/// replaced, as when it lives in a folder this user cannot write to.
pub fn install(
    release: &Release,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
    if !is_valid_download_url(&release.url) {
        return Err(UpdateError::Network(
            "release asset URL is not an allowed GitHub host".into(),
        ));
    }
    if !is_valid_sha256(&release.sha256) {
        return Err(UpdateError::Checksum);
    }
    let exe = running_executable()?;
    let (staged, file) = create_staging_file(&exe)?;
    let result = download(release, &staged, file, &mut progress).and_then(|()| {
        self_replace::self_replace(&staged)?;
        Ok(())
    });
    let _ = fs::remove_file(&staged);
    result.map(|()| exe)
}

/// Creates a uniquely named, non-existing staging file in a private user-owned folder.
fn create_staging_file(exe: &Path) -> io::Result<(PathBuf, fs::File)> {
    let name = format!(".overture-update-{}.tmp", crate::random::token(16));
    let mut dirs = Vec::with_capacity(2);
    if let Some(parent) = exe.parent().filter(|p| !p.as_os_str().is_empty()) {
        dirs.push(parent.to_path_buf());
    }
    dirs.push(crate::paths::cache_dir());

    let mut last_error = None;
    for dir in dirs {
        if let Err(error) = fs::create_dir_all(&dir) {
            last_error = Some(error);
            continue;
        }
        let path = dir.join(&name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o700);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("no writable staging directory")))
}

/// Writes `release`'s executable to `target`, checking its digest.
fn download(
    release: &Release,
    target: &Path,
    mut file: fs::File,
    progress: &mut impl FnMut(u64, u64),
) -> Result<(), UpdateError> {
    let mut response = ureq::get(&release.url)
        .header("User-Agent", "Overture")
        .call()?;
    let total = response.body().content_length().unwrap_or(release.size);
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .reader();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut received = 0;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
        received += read as u64;
        progress(received, total);
    }
    file.sync_all()?;
    drop(file);
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != release.sha256 {
        return Err(UpdateError::Checksum);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Whether `url` is an HTTPS download URL on an allowed GitHub release host.
fn is_valid_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    ALLOWED_DOWNLOAD_HOSTS
        .iter()
        .any(|host| authority.eq_ignore_ascii_case(host))
}

/// Whether `digest` is a 64-character hexadecimal SHA-256 digest.
fn is_valid_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The running executable's path, without the marker Linux adds once it is replaced.
fn running_executable() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .to_str()
        .and_then(|path| path.strip_suffix(" (deleted)"))
        .map_or(exe.clone(), PathBuf::from))
}

/// Whether version `candidate` comes after `current`; both are `YY.M.N`.
fn newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// The numbers of a `YY.M.N` version, ignoring any `-pre` suffix.
fn parse(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(str::parse::<u32>);
    let parsed = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

/// The fields of GitHub's release answer that matter here.
#[derive(Debug, Deserialize)]
struct Latest {
    tag_name: String,
    html_url: String,
    assets: Vec<Asset>,
}

/// One file of a release.
#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{is_valid_download_url, is_valid_sha256, newer, parse};

    #[test]
    fn versions_order_by_year_month_then_count() {
        assert!(newer("26.12.1", "26.12.0"));
        assert!(newer("27.1.0", "26.12.9"));
        assert!(newer("26.12.10", "26.12.9"));
        assert!(!newer("26.12.0", "26.12.0"));
        assert!(!newer("26.11.5", "26.12.0"));
        assert!(newer("26.12.0", "0.0.0"));
    }

    #[test]
    fn malformed_versions_are_never_newer() {
        assert_eq!(parse("main-123"), None);
        assert_eq!(parse("26.12"), None);
        assert!(!newer("main-5043-1", "26.12.0"));
    }

    #[test]
    fn download_urls_and_digests_are_strictly_validated() {
        assert!(is_valid_download_url(
            "https://github.com/PolarisPyra/Overture/releases/download/v26.12.1/overture-linux-x64"
        ));
        assert!(is_valid_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(!is_valid_download_url("http://github.com/foo"));
        assert!(!is_valid_download_url("https://github.com@evil.com/foo"));
        assert!(!is_valid_download_url("https://evil.github.com/foo"));
        assert!(!is_valid_download_url("https://github.com:8443/foo"));

        assert!(is_valid_sha256(&"a".repeat(64)));
        assert!(!is_valid_sha256(&"a".repeat(63)));
        assert!(!is_valid_sha256(&format!("{}z", "a".repeat(63))));
    }
}

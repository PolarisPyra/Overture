//! Shared catalog building for file based providers (WebDAV, SMB, cloud storage).
//!
//! File based sources expose folders, not tags. A crawl yields [`FileEntry`] values; this
//! module turns them into [`RemoteTrack`]s (title from the file name, format, size, mtime),
//! attaches folder artwork (`cover.jpg`, `folder.png`, ...) and sidecar `.lrc` lyrics found
//! next to each audio file, and parses `.m3u`/`.m3u8` playlists. The integration layer reads
//! real tags through [`crate::Provider::open_stream`].

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;

use crate::error::Result;
use crate::lyrics::parse_lrc;
use crate::model::{Lyrics, PlaylistEntry, RemotePlaylist, RemoteTrack, SyncMode, SyncPhase};
use crate::provider::{CancelToken, Emitter};
use crate::util::{
    COVER_STEMS, IMAGE_EXTENSIONS, PLAYLIST_EXTENSIONS, decode_percent, extension, file_stem,
    is_audio_file, mime_for_extension,
};

/// Number of tracks per emitted batch.
const BATCH: usize = 500;

/// One file found while crawling a file based source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileEntry {
    /// Provider specific id (path for WebDAV/SMB, file id for cloud drives).
    pub id: String,
    /// Slash separated path from the source root, starting with `/`.
    pub path: String,
    /// Size in bytes.
    pub size: Option<u64>,
    /// Modification time (Unix seconds).
    pub modified: Option<i64>,
}

/// Files relevant to the catalog, split by role.
#[derive(Debug, Default)]
pub(crate) struct FileCatalog {
    pub tracks: Vec<RemoteTrack>,
    pub playlists: Vec<FileEntry>,
}

/// Returns `true` for files a crawl should keep (audio, artwork, lyrics, playlists).
pub(crate) fn is_relevant(name: &str) -> bool {
    extension(name).is_some_and(|ext| {
        is_audio_file(name)
            || IMAGE_EXTENSIONS.contains(&ext.as_str())
            || PLAYLIST_EXTENSIONS.contains(&ext.as_str())
            || ext == "lrc"
    })
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Builds tracks from crawled files.
pub(crate) fn build_catalog(entries: &[FileEntry]) -> FileCatalog {
    let mut by_dir: HashMap<&str, Vec<&FileEntry>> = HashMap::new();
    for entry in entries {
        by_dir.entry(parent(&entry.path)).or_default().push(entry);
    }
    let mut catalog = FileCatalog::default();
    let mut dirs: Vec<_> = by_dir.into_iter().collect();
    dirs.sort_by(|a, b| a.0.cmp(b.0));
    for (_, mut files) in dirs {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let cover = folder_cover(&files);
        let lyrics: HashMap<String, &str> = files
            .iter()
            .filter(|file| extension(&file.path).as_deref() == Some("lrc"))
            .map(|file| (file_stem(&file.path).to_lowercase(), file.id.as_str()))
            .collect();
        for file in files {
            let Some(ext) = extension(&file.path) else {
                continue;
            };
            if PLAYLIST_EXTENSIONS.contains(&ext.as_str()) {
                catalog.playlists.push(file.clone());
                continue;
            }
            if !is_audio_file(&file.path) {
                continue;
            }
            let stem = file_stem(&file.path);
            let lyrics_file = lyrics.get(&stem.to_lowercase()).map(|id| (*id).to_owned());
            catalog.tracks.push(RemoteTrack {
                id: file.id.clone(),
                title: stem.to_owned(),
                content_type: mime_for_extension(&ext).map(str::to_owned),
                format: Some(ext),
                size: file.size,
                path: Some(file.path.clone()),
                cover_id: cover.clone(),
                has_lyrics: lyrics_file.as_ref().map(|_| true),
                lyrics_file,
                modified: file.modified,
                ..RemoteTrack::default()
            });
        }
    }
    catalog
}

fn folder_cover(files: &[&FileEntry]) -> Option<String> {
    let images: Vec<&&FileEntry> = files
        .iter()
        .filter(|file| {
            extension(&file.path).is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.as_str()))
        })
        .collect();
    COVER_STEMS
        .iter()
        .find_map(|wanted| {
            images
                .iter()
                .find(|file| file_stem(&file.path).eq_ignore_ascii_case(wanted))
        })
        .or_else(|| images.first())
        .map(|file| file.id.clone())
}

/// Normalizes a slash separated path, resolving `.` and `..`.
pub(crate) fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Parses an M3U/M3U8 playlist file into a read-only [`RemotePlaylist`].
///
/// Entries are resolved relative to the playlist's folder and matched against `tracks_by_path`
/// (lowercased normalized path to track id). Entries that do not match a crawled track are
/// dropped because they cannot be played from this source.
pub(crate) fn parse_m3u(
    playlist: &FileEntry,
    text: &str,
    tracks_by_path: &HashMap<String, String>,
) -> RemotePlaylist {
    let dir = parent(&playlist.path);
    let mut name = file_stem(&playlist.path).to_owned();
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if let Some(title) = line.strip_prefix("#PLAYLIST:") {
            if !title.trim().is_empty() {
                title.trim().clone_into(&mut name);
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut location = line.replace('\\', "/");
        if let Some(stripped) = location.strip_prefix("file://") {
            location = decode_percent(stripped);
        }
        let resolved = if location.starts_with('/') {
            normalize_path(&location)
        } else {
            normalize_path(&format!("{dir}/{location}"))
        };
        if let Some(track_id) = tracks_by_path.get(&resolved.to_lowercase()) {
            entries.push(PlaylistEntry {
                entry_id: entries.len().to_string(),
                track_id: track_id.clone(),
            });
        }
    }
    RemotePlaylist {
        id: playlist.id.clone(),
        name,
        editable: false,
        track_count: Some(crate::util::clamp_u32(entries.len() as u64)),
        modified: playlist.modified,
        entries,
        ..RemotePlaylist::default()
    }
}

/// Emits a crawled file catalog: tracks in batches, then parsed playlists.
///
/// With [`SyncMode::Since`] only tracks modified after the timestamp are emitted and the sync
/// is reported incomplete. `read_text` fetches a small text file (playlist) by id.
pub(crate) fn emit_catalog(
    entries: &[FileEntry],
    mode: SyncMode,
    emitter: &mut Emitter<'_>,
    cancel: &CancelToken,
    read_text: &dyn Fn(&FileEntry) -> Result<String>,
) -> Result<bool> {
    let catalog = build_catalog(entries);
    let tracks_by_path: HashMap<String, String> = catalog
        .tracks
        .iter()
        .filter_map(|track| Some((track.path.as_ref()?.to_lowercase(), track.id.clone())))
        .collect();
    let since = match mode {
        SyncMode::Full => None,
        SyncMode::Since(since) => Some(since),
    };
    let tracks: Vec<RemoteTrack> = catalog
        .tracks
        .into_iter()
        .filter(|track| since.is_none_or(|since| track.modified.is_none_or(|m| m > since)))
        .collect();
    let total = tracks.len() as u64;
    let mut done = 0_u64;
    let mut iter = tracks.into_iter().peekable();
    while iter.peek().is_some() {
        cancel.check()?;
        let batch: Vec<RemoteTrack> = iter.by_ref().take(BATCH).collect();
        done += batch.len() as u64;
        emitter.tracks(batch);
        emitter.progress(SyncPhase::Tracks, done, Some(total));
    }
    let mut playlists = Vec::with_capacity(catalog.playlists.len());
    for (index, file) in catalog.playlists.iter().enumerate() {
        cancel.check()?;
        let text = read_text(file)?;
        playlists.push(parse_m3u(file, &text, &tracks_by_path));
        emitter.progress(
            SyncPhase::Playlists,
            index as u64 + 1,
            Some(catalog.playlists.len() as u64),
        );
    }
    emitter.playlists(playlists);
    Ok(since.is_none())
}

/// Reads sidecar lyrics for a track of a file based provider.
pub(crate) fn sidecar_lyrics(
    track: &RemoteTrack,
    read_text: &dyn Fn(&str) -> Result<String>,
) -> Result<Option<Lyrics>> {
    let Some(file) = track.lyrics_file.as_deref() else {
        return Ok(None);
    };
    let lyrics = parse_lrc(&read_text(file)?);
    Ok((!lyrics.is_empty()).then_some(lyrics))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            id: format!("id:{path}"),
            path: path.into(),
            size: Some(10),
            modified: Some(100),
        }
    }

    #[test]
    fn builds_tracks_with_covers_and_lyrics() {
        let entries = vec![
            entry("/A/B/01 Song.flac"),
            entry("/A/B/01 song.lrc"),
            entry("/A/B/back.jpg"),
            entry("/A/B/Folder.JPG"),
            entry("/A/C/x.mp3"),
            entry("/A/C/scan.png"),
            entry("/A/list.m3u8"),
            entry("/A/readme.txt"),
        ];
        let catalog = build_catalog(&entries);
        assert_eq!(catalog.tracks.len(), 2);
        let song = &catalog.tracks[0];
        assert_eq!(song.title, "01 Song");
        assert_eq!(song.format.as_deref(), Some("flac"));
        assert_eq!(song.cover_id.as_deref(), Some("id:/A/B/Folder.JPG"));
        assert_eq!(song.lyrics_file.as_deref(), Some("id:/A/B/01 song.lrc"));
        assert_eq!(
            catalog.tracks[1].cover_id.as_deref(),
            Some("id:/A/C/scan.png")
        );
        assert_eq!(catalog.playlists.len(), 1);
        assert!(is_relevant("a.lrc") && !is_relevant("a.txt"));
    }

    #[test]
    fn parses_m3u_relative_and_absolute() {
        let mut by_path = HashMap::new();
        by_path.insert("/music/a/1.mp3".to_owned(), "t1".to_owned());
        by_path.insert("/music/b/2 x.flac".to_owned(), "t2".to_owned());
        let playlist = entry("/Music/lists/mix.m3u");
        let text = "#EXTM3U\n#PLAYLIST:Road Mix\n#EXTINF:1,a\n../A/1.mp3\nfile:///Music/B/2%20x.flac\nmissing.mp3\n..\\A\\1.mp3\n";
        let parsed = parse_m3u(&playlist, text, &by_path);
        assert_eq!(parsed.name, "Road Mix");
        let ids: Vec<_> = parsed.entries.iter().map(|e| e.track_id.as_str()).collect();
        assert_eq!(ids, vec!["t1", "t2", "t1"]);
        assert!(!parsed.editable);
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_path("/a/./b/../c//d"), "/a/c/d");
        assert_eq!(normalize_path("../x"), "/x");
    }

    #[test]
    fn incremental_emit_filters_by_mtime() {
        let mut old = entry("/a.mp3");
        old.modified = Some(10);
        let new = entry("/b.mp3");
        let mut events = Vec::new();
        let mut sink = |e| events.push(e);
        let mut emitter = Emitter::new(&mut sink);
        let complete = emit_catalog(
            &[old, new],
            SyncMode::Since(50),
            &mut emitter,
            &CancelToken::new(),
            &|_| Ok(String::new()),
        )
        .unwrap();
        assert!(!complete);
        assert_eq!(emitter.finish(complete).tracks, 1);
    }
}

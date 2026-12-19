//! Writing edited tags back into audio files.
//!
//! A [`TagEdit`] says, field by field, whether to keep each file's own value,
//! clear it or set it, so one edit applies to many files that disagree on the
//! fields left alone. [`write_tags`] applies it to one file with Lofty.

// Rust guideline compliant 2026-10-09

use std::{fmt, io::Cursor, path::Path, sync::Arc};

use lofty::{
    config::WriteOptions,
    file::{AudioFile, TaggedFileExt},
    picture::{Picture, PictureType},
    tag::{Accessor, ItemKey, ItemValue, Tag, TagItem},
};

use crate::tags::{values, year};

/// Separator between the values of a multi-value field, as the library shows them.
pub const VALUE_SEPARATOR: char = ';';

/// What to do with one field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Change<T> {
    /// Leave each file's value as it is.
    #[default]
    Keep,
    /// Remove the field.
    Clear,
    /// Write this value.
    Set(T),
}

impl<T> Change<T> {
    /// Whether this leaves the field alone.
    #[must_use]
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}

/// The changes to make to the tags of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagEdit {
    /// The track title.
    pub title: Change<String>,
    /// The track artists, several separated by [`VALUE_SEPARATOR`].
    pub artist: Change<String>,
    /// The album title.
    pub album: Change<String>,
    /// The album artists, several separated by [`VALUE_SEPARATOR`].
    pub album_artist: Change<String>,
    /// The genres, several separated by [`VALUE_SEPARATOR`].
    pub genre: Change<String>,
    /// The composers, several separated by [`VALUE_SEPARATOR`].
    pub composer: Change<String>,
    /// The comment.
    pub comment: Change<String>,
    /// The release year.
    pub year: Change<u16>,
    /// The track number.
    pub track_no: Change<u32>,
    /// The disc number.
    pub disc_no: Change<u32>,
    /// The front cover, as encoded image bytes; clearing removes every embedded picture.
    pub cover: Change<Arc<[u8]>>,
}

impl TagEdit {
    /// Whether the edit changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.title.is_keep()
            && self.artist.is_keep()
            && self.album.is_keep()
            && self.album_artist.is_keep()
            && self.genre.is_keep()
            && self.composer.is_keep()
            && self.comment.is_keep()
            && self.year.is_keep()
            && self.track_no.is_keep()
            && self.disc_no.is_keep()
            && self.cover.is_keep()
    }
}

/// Why the tags of a file could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagWriteError {
    /// The file could not be read as audio.
    Read(String),
    /// The file's format holds no tags Lofty can write.
    Unsupported,
    /// The new cover is not an image Lofty recognizes.
    Picture(String),
    /// Saving the file failed.
    Write(String),
}

impl fmt::Display for TagWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "cannot read the file: {error}"),
            Self::Unsupported => f.write_str("this format cannot hold tags"),
            Self::Picture(error) => write!(f, "the cover is not a usable image: {error}"),
            Self::Write(error) => write!(f, "cannot save the file: {error}"),
        }
    }
}

impl std::error::Error for TagWriteError {}

/// The tag values of one file as an editor shows them, before any fallback the library applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagValues {
    /// The track title, empty when untagged.
    pub title: String,
    /// The track artists, joined with `; `.
    pub artist: String,
    /// The album title.
    pub album: String,
    /// The album artists, joined with `; `.
    pub album_artist: String,
    /// The genres, joined with `; `.
    pub genre: String,
    /// The composers, joined with `; `.
    pub composer: String,
    /// The comment.
    pub comment: String,
    /// The release year.
    pub year: Option<u16>,
    /// The track number.
    pub track_no: Option<u32>,
    /// The disc number.
    pub disc_no: Option<u32>,
    /// Whether a picture is embedded.
    pub has_picture: bool,
}

/// Reads the tag values of the file at `path`, without the library's fallbacks.
///
/// # Errors
///
/// Returns [`TagWriteError::Read`] when the file cannot be read as audio.
pub fn read_values(path: &Path) -> Result<TagValues, TagWriteError> {
    let file =
        lofty::read_from_path(path).map_err(|error| TagWriteError::Read(error.to_string()))?;
    let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) else {
        return Ok(TagValues::default());
    };
    let joined = |keys: &[ItemKey]| values(Some(tag), keys).join("; ");
    let first = |keys: &[ItemKey]| {
        values(Some(tag), keys)
            .first()
            .map(|value| (*value).to_owned())
            .unwrap_or_default()
    };
    let artist = {
        let tracked = joined(&[ItemKey::TrackArtist]);
        if tracked.is_empty() {
            joined(&[ItemKey::TrackArtists])
        } else {
            tracked
        }
    };
    Ok(TagValues {
        title: first(&[ItemKey::TrackTitle]),
        artist,
        album: first(&[ItemKey::AlbumTitle]),
        album_artist: joined(&[ItemKey::AlbumArtist, ItemKey::AlbumArtists]),
        genre: joined(&[ItemKey::Genre]),
        composer: joined(&[ItemKey::Composer]),
        comment: first(&[ItemKey::Comment]),
        year: year(tag),
        track_no: tag.track(),
        disc_no: tag.disk(),
        has_picture: !tag.pictures().is_empty(),
    })
}

/// Applies `edit` to the tags of the file at `path`, writing its primary tag.
///
/// A file without a primary tag gets one, started from a copy of any other
/// tag it has so no value is lost.
///
/// # Errors
///
/// Returns why the file could not be read, tagged or saved; the file is then unchanged.
pub fn write_tags(path: &Path, edit: &TagEdit) -> Result<(), TagWriteError> {
    if edit.is_empty() {
        return Ok(());
    }
    let mut file =
        lofty::read_from_path(path).map_err(|error| TagWriteError::Read(error.to_string()))?;
    let tag_type = file.primary_tag_type();
    if file.tag(tag_type).is_none() {
        let tag = file.first_tag().map_or_else(
            || Tag::new(tag_type),
            |other| {
                let mut tag = other.clone();
                tag.re_map(tag_type);
                tag
            },
        );
        file.insert_tag(tag);
    }
    let tag = file.tag_mut(tag_type).ok_or(TagWriteError::Unsupported)?;
    apply(tag, edit)?;
    file.save_to_path(path, WriteOptions::default())
        .map_err(|error| TagWriteError::Write(error.to_string()))
}

/// Applies `edit` to `tag`.
fn apply(tag: &mut Tag, edit: &TagEdit) -> Result<(), TagWriteError> {
    single(tag, &[ItemKey::TrackTitle], &edit.title);
    multiple(
        tag,
        &[ItemKey::TrackArtist, ItemKey::TrackArtists],
        &edit.artist,
    );
    single(tag, &[ItemKey::AlbumTitle], &edit.album);
    multiple(
        tag,
        &[ItemKey::AlbumArtist, ItemKey::AlbumArtists],
        &edit.album_artist,
    );
    multiple(tag, &[ItemKey::Genre], &edit.genre);
    multiple(tag, &[ItemKey::Composer], &edit.composer);
    single(tag, &[ItemKey::Comment], &edit.comment);
    match edit.year {
        Change::Keep => {}
        Change::Clear => clear_year(tag),
        Change::Set(year) => {
            clear_year(tag);
            tag.insert_text(ItemKey::RecordingDate, year.to_string());
        }
    }
    match edit.track_no {
        Change::Keep => {}
        Change::Clear => tag.remove_track(),
        Change::Set(no) => tag.set_track(no),
    }
    match edit.disc_no {
        Change::Keep => {}
        Change::Clear => tag.remove_disk(),
        Change::Set(no) => tag.set_disk(no),
    }
    match &edit.cover {
        Change::Keep => {}
        Change::Clear => remove_pictures(tag),
        Change::Set(bytes) => {
            let mut picture = Picture::from_reader(&mut Cursor::new(&**bytes))
                .map_err(|error| TagWriteError::Picture(error.to_string()))?;
            picture.set_pic_type(PictureType::CoverFront);
            tag.remove_picture_type(PictureType::CoverFront);
            tag.push_picture(picture);
        }
    }
    Ok(())
}

/// Sets or clears a single-value field stored under `keys`, the first being where it is written.
fn single(tag: &mut Tag, keys: &[ItemKey], change: &Change<String>) {
    let value = match change {
        Change::Keep => return,
        Change::Clear => "",
        Change::Set(value) => value.trim(),
    };
    for &key in keys {
        tag.remove_key(key);
    }
    if !value.is_empty() {
        tag.insert_text(keys[0], value.to_owned());
    }
}

/// Like [`single`], writing each value separated by [`VALUE_SEPARATOR`] as its own item.
fn multiple(tag: &mut Tag, keys: &[ItemKey], change: &Change<String>) {
    let value = match change {
        Change::Keep => return,
        Change::Clear => "",
        Change::Set(value) => value.as_str(),
    };
    for &key in keys {
        tag.remove_key(key);
    }
    for part in split_values(value) {
        tag.push(TagItem::new(keys[0], ItemValue::Text(part.to_owned())));
    }
}

/// The non-empty, trimmed values of a multi-value field.
#[must_use]
pub fn split_values(value: &str) -> Vec<&str> {
    value
        .split(VALUE_SEPARATOR)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

/// Removes every field the library reads a year from.
fn clear_year(tag: &mut Tag) {
    for key in [
        ItemKey::Year,
        ItemKey::RecordingDate,
        ItemKey::ReleaseDate,
        ItemKey::OriginalReleaseDate,
    ] {
        tag.remove_key(key);
    }
}

/// Removes every embedded picture, since the library falls back to any of them.
fn remove_pictures(tag: &mut Tag) {
    let types: Vec<PictureType> = tag.pictures().iter().map(Picture::pic_type).collect();
    for pic_type in types {
        tag.remove_picture_type(pic_type);
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, process::Command};

    use super::*;
    use crate::{
        artwork::cover_for,
        tags::{ScanOptions, read},
    };

    #[test]
    fn values_split_on_the_separator() {
        assert_eq!(split_values(" A ; B;;C "), vec!["A", "B", "C"]);
        assert!(split_values(" ; ").is_empty());
    }

    #[test]
    fn empty_edits_change_nothing() {
        assert!(TagEdit::default().is_empty());
        let edit = TagEdit {
            year: Change::Clear,
            ..TagEdit::default()
        };
        assert!(!edit.is_empty());
    }

    /// A tiny PNG, the smallest image Lofty accepts as a picture.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    /// Makes a one-second silent file at `path` with ffmpeg, or returns false without it.
    fn silence(path: &Path, title: &str) -> bool {
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=44100:cl=stereo",
                "-t",
                "1",
            ])
            .args([
                "-metadata",
                &format!("title={title}"),
                "-metadata",
                "artist=Old",
                "-metadata",
                "date=1999",
            ])
            .arg(path)
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn edits_are_written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("overture-tag-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A folder image is only the fallback: embedded art must win over it.
        let folder_art: &[u8] = b"folder art";
        std::fs::write(dir.join("cover.jpg"), folder_art).unwrap();
        for extension in ["flac", "mp3", "m4a", "ogg", "opus"] {
            let path: PathBuf = dir.join(format!("song.{extension}"));
            if !silence(&path, "Song") {
                eprintln!("ffmpeg unavailable; skipping {extension}");
                continue;
            }
            let edit = TagEdit {
                artist: Change::Set("New One; New Two".to_owned()),
                album: Change::Set("Album".to_owned()),
                year: Change::Set(2024),
                track_no: Change::Set(7),
                disc_no: Change::Set(2),
                cover: Change::Set(Arc::from(PNG)),
                ..TagEdit::default()
            };
            write_tags(&path, &edit).unwrap_or_else(|error| panic!("{extension}: {error}"));
            let track = read(&path, 0, 0, 0, &ScanOptions::default()).unwrap();
            assert_eq!(&*track.title, "Song", "{extension}: kept title");
            assert_eq!(&*track.artist, "New One; New Two", "{extension}: artist");
            assert_eq!(&*track.album, "Album", "{extension}: album");
            assert_eq!(track.year, Some(2024), "{extension}: year");
            assert_eq!(track.track_no, Some(7), "{extension}: track");
            assert_eq!(track.disc_no, Some(2), "{extension}: disc");
            assert_eq!(
                cover_for(&path).as_deref(),
                Some(PNG),
                "{extension}: embedded cover wins"
            );
            let values = read_values(&path).unwrap();
            assert_eq!(values.artist, "New One; New Two", "{extension}: raw artist");
            assert_eq!(
                values.album_artist, "",
                "{extension}: no album artist fallback"
            );
            assert!(values.has_picture, "{extension}: picture");

            let clear = TagEdit {
                year: Change::Clear,
                track_no: Change::Clear,
                cover: Change::Clear,
                ..TagEdit::default()
            };
            write_tags(&path, &clear).unwrap_or_else(|error| panic!("{extension}: {error}"));
            let track = read(&path, 0, 0, 0, &ScanOptions::default()).unwrap();
            assert_eq!(track.year, None, "{extension}: year cleared");
            assert_eq!(track.track_no, None, "{extension}: track cleared");
            assert_eq!(track.disc_no, Some(2), "{extension}: disc kept");
            assert_eq!(
                cover_for(&path).as_deref(),
                Some(folder_art),
                "{extension}: cleared cover falls back to the folder"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

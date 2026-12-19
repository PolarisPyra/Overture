//! Browsing views: genres, credits by role, years and decades, folders and compilations.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::{
    models::{AlbumId, Library, Track},
    text::fold,
};

/// A name with how many tracks and albums carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameCount {
    /// The name, in its first-seen spelling.
    pub name: Arc<str>,
    /// Tracks carrying it.
    pub track_count: usize,
    /// Albums with at least one such track.
    pub album_count: usize,
}

/// A credit role on a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Performing artist.
    Artist,
    /// Album artist.
    AlbumArtist,
    /// Composer.
    Composer,
    /// Performer (musician credit).
    Performer,
}

/// Tracks of one decade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decade {
    /// First year of the decade, for example 1990.
    pub start: u16,
    /// Tracks released in it.
    pub track_count: usize,
    /// Albums with a track released in it.
    pub album_count: usize,
}

/// One folder of the folder view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNode {
    /// Full path.
    pub path: PathBuf,
    /// Last path component (the full path for the root).
    pub name: String,
    /// Subfolders, by name.
    pub children: Vec<FolderNode>,
    /// Tracks directly inside, as indices into [`Library::tracks`], by file name.
    pub tracks: Vec<usize>,
    /// Tracks in this folder and every subfolder.
    pub total_tracks: usize,
    /// Length of every track in this folder and its subfolders.
    pub total_duration: Duration,
}

impl FolderNode {
    /// The node at `path` within this tree.
    #[must_use]
    pub fn find(&self, path: &Path) -> Option<&Self> {
        if self.path == path {
            return Some(self);
        }
        if !path.starts_with(&self.path) {
            return None;
        }
        self.children.iter().find_map(|child| child.find(path))
    }
}

fn values<'a>(split: &'a [Arc<str>], raw: &'a Arc<str>) -> Vec<&'a Arc<str>> {
    if split.is_empty() {
        if raw.trim().is_empty() {
            Vec::new()
        } else {
            vec![raw]
        }
    } else {
        split.iter().collect()
    }
}

/// The names `track` is credited with for `role`.
fn credited(track: &Track, role: Role) -> Vec<&Arc<str>> {
    match role {
        Role::Artist => values(&track.artists, &track.artist),
        Role::AlbumArtist => values(&track.album_artists, &track.album_artist),
        Role::Composer => values(&track.composers, &track.composer),
        Role::Performer => track.performers.iter().collect(),
    }
}

/// Counts tracks and albums per name, merging spellings that fold alike, sorted by name.
fn count<'a>(
    library: &'a Library,
    names: impl Fn(&'a Track) -> Vec<&'a Arc<str>>,
) -> Vec<NameCount> {
    let mut found: HashMap<String, (Arc<str>, usize, HashSet<usize>)> = HashMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        let album = library.album_of.get(index).map(|album| album.0);
        let mut seen = HashSet::new();
        for name in names(track) {
            let key = fold(name);
            if !seen.insert(key.clone()) {
                continue;
            }
            let entry = found
                .entry(key)
                .or_insert_with(|| (Arc::clone(name), 0, HashSet::new()));
            entry.1 += 1;
            entry.2.extend(album);
        }
    }
    let mut counts: Vec<(String, NameCount)> = found
        .into_iter()
        .map(|(key, (name, track_count, albums))| {
            (
                key,
                NameCount {
                    name,
                    track_count,
                    album_count: albums.len(),
                },
            )
        })
        .collect();
    counts.sort_by(|left, right| left.0.cmp(&right.0));
    counts.into_iter().map(|(_, count)| count).collect()
}

/// Every genre with its track and album counts, by name.
#[must_use]
pub fn genres(library: &Library) -> Vec<NameCount> {
    count(library, |track| values(&track.genres, &track.genre))
}

/// Every name credited for `role` with track and album counts, by name.
#[must_use]
pub fn credits(library: &Library, role: Role) -> Vec<NameCount> {
    count(library, |track| credited(track, role))
}

/// Every composer with track and album counts, by name.
#[must_use]
pub fn composers(library: &Library) -> Vec<NameCount> {
    credits(library, Role::Composer)
}

/// Indices of the tracks with genre `genre` (compared case- and accent-insensitively).
#[must_use]
pub fn tracks_in_genre(library: &Library, genre: &str) -> Vec<usize> {
    tracks_credited(library, genre, |track| values(&track.genres, &track.genre))
}

/// Indices of the tracks crediting `name` for `role`.
#[must_use]
pub fn tracks_by(library: &Library, role: Role, name: &str) -> Vec<usize> {
    tracks_credited(library, name, |track| credited(track, role))
}

fn tracks_credited<'a>(
    library: &'a Library,
    name: &str,
    names: impl Fn(&'a Track) -> Vec<&'a Arc<str>>,
) -> Vec<usize> {
    let wanted = fold(name);
    library
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| names(track).iter().any(|value| fold(value) == wanted))
        .map(|(index, _)| index)
        .collect()
}

/// Track count per release year, oldest first; tracks without a year are left out.
#[must_use]
pub fn years(library: &Library) -> Vec<(u16, usize)> {
    let mut years: BTreeMap<u16, usize> = BTreeMap::new();
    for year in library.tracks.iter().filter_map(|track| track.year) {
        *years.entry(year).or_default() += 1;
    }
    years.into_iter().collect()
}

/// Track and album counts per decade, oldest first.
#[must_use]
pub fn decades(library: &Library) -> Vec<Decade> {
    let mut decades: BTreeMap<u16, (usize, HashSet<usize>)> = BTreeMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        let Some(year) = track.year else {
            continue;
        };
        let entry = decades.entry(year - year % 10).or_default();
        entry.0 += 1;
        entry
            .1
            .extend(library.album_of.get(index).map(|album| album.0));
    }
    decades
        .into_iter()
        .map(|(start, (track_count, albums))| Decade {
            start,
            track_count,
            album_count: albums.len(),
        })
        .collect()
}

/// Indices of the tracks released from `from` to `to`, both inclusive.
#[must_use]
pub fn tracks_in_years(library: &Library, from: u16, to: u16) -> Vec<usize> {
    library
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.year.is_some_and(|year| (from..=to).contains(&year)))
        .map(|(index, _)| index)
        .collect()
}

/// Albums marked as compilations or credited to Various Artists.
#[must_use]
pub fn compilations(library: &Library) -> Vec<AlbumId> {
    library
        .albums
        .iter()
        .enumerate()
        .filter(|(_, album)| {
            album.compilation || fold(&album.artist) == fold(crate::models::VARIOUS_ARTISTS)
        })
        .map(|(index, _)| AlbumId(index))
        .collect()
}

/// The folder tree of local tracks, rooted at their deepest common folder.
///
/// Returns `None` when the library has no local files.
#[must_use]
pub fn folder_tree(library: &Library) -> Option<FolderNode> {
    let mut direct: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        if track.is_remote() {
            continue;
        }
        if let Some(folder) = track.path.parent() {
            direct.entry(folder.to_path_buf()).or_default().push(index);
        }
    }
    let mut folders = direct.keys();
    let mut root = folders.next()?.clone();
    for folder in folders {
        while !folder.starts_with(&root) {
            if !root.pop() {
                break;
            }
        }
    }
    // Every ancestor between the root and a folder with tracks becomes a node too.
    let mut children: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for folder in direct.keys() {
        let mut current = folder.clone();
        while current != root {
            let Some(parent) = current.parent().map(Path::to_path_buf) else {
                break;
            };
            let siblings = children.entry(parent.clone()).or_default();
            if siblings.contains(&current) {
                break;
            }
            siblings.push(current);
            current = parent;
        }
    }
    Some(build(&root, &root, &direct, &children, library))
}

fn build(
    path: &Path,
    root: &Path,
    direct: &BTreeMap<PathBuf, Vec<usize>>,
    children: &BTreeMap<PathBuf, Vec<PathBuf>>,
    library: &Library,
) -> FolderNode {
    let mut nodes: Vec<FolderNode> = children
        .get(path)
        .map(|paths| {
            paths
                .iter()
                .map(|child| build(child, root, direct, children, library))
                .collect()
        })
        .unwrap_or_default();
    nodes.sort_by_cached_key(|node| fold(&node.name));
    let mut tracks = direct.get(path).cloned().unwrap_or_default();
    tracks.sort_by_key(|&index| {
        let track = &library.tracks[index];
        (track.path.file_name().map(fold_os), track.cue_no)
    });
    let own: Duration = tracks
        .iter()
        .map(|&index| library.tracks[index].duration)
        .sum();
    FolderNode {
        name: if path == root {
            path.to_string_lossy().into_owned()
        } else {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        },
        path: path.to_path_buf(),
        total_tracks: tracks.len() + nodes.iter().map(|node| node.total_tracks).sum::<usize>(),
        total_duration: own
            + nodes
                .iter()
                .map(|node| node.total_duration)
                .sum::<Duration>(),
        children: nodes,
        tracks,
    }
}

fn fold_os(name: &std::ffi::OsStr) -> String {
    fold(&name.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TrackId;

    fn track(id: i64, path: &str, genre: &str, year: Option<u16>) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(path),
            title: format!("t{id}").into(),
            artist: "A".into(),
            album_artist: "A".into(),
            album: format!("album {}", id % 2).into(),
            genre: genre.into(),
            year,
            duration: Duration::from_secs(100),
            ..Track::default()
        }
    }

    fn library() -> Library {
        let mut tracks = vec![
            track(1, "/music/rock/a/01.flac", "Rock", Some(1994)),
            track(2, "/music/rock/a/02.flac", "rock", Some(1999)),
            track(3, "/music/rock/b/01.flac", "Jazz", Some(2003)),
            track(4, "/music/jazz/01.flac", "", None),
            track(5, "provider://1/xyz", "Jazz", Some(2001)),
        ];
        tracks[0].composers = vec![Arc::from("Bach"), Arc::from("Händel")].into();
        tracks[1].composers = vec![Arc::from("handel")].into();
        tracks[4].provider_id = Some(1);
        Library::new(tracks)
    }

    #[test]
    fn genres_and_composers_merge_spellings() {
        let library = library();
        let genres = genres(&library);
        // The first spelling in library order wins, whichever case it has.
        let names: Vec<(String, usize)> = genres
            .iter()
            .map(|genre| (genre.name.to_lowercase(), genre.track_count))
            .collect();
        assert_eq!(names, [("jazz".to_owned(), 2), ("rock".to_owned(), 2)]);
        let composers = composers(&library);
        let names: Vec<(&str, usize)> = composers
            .iter()
            .map(|composer| (&*composer.name, composer.track_count))
            .collect();
        assert_eq!(names[0], ("Bach", 1));
        assert_eq!(fold(names[1].0), "handel");
        assert_eq!(names[1].1, 2);
        assert_eq!(tracks_by(&library, Role::Composer, "HANDEL").len(), 2);
        assert_eq!(tracks_in_genre(&library, "jazz").len(), 2);
    }

    #[test]
    fn years_and_decades() {
        let library = library();
        assert_eq!(
            years(&library),
            [(1994, 1), (1999, 1), (2001, 1), (2003, 1)]
        );
        let decades = decades(&library);
        assert_eq!(decades.len(), 2);
        assert_eq!((decades[0].start, decades[0].track_count), (1990, 2));
        assert_eq!((decades[1].start, decades[1].track_count), (2000, 2));
        assert_eq!(tracks_in_years(&library, 2000, 2009).len(), 2);
    }

    #[test]
    fn folder_tree_skips_remote_and_nests() {
        let library = library();
        let tree = folder_tree(&library).unwrap();
        assert_eq!(tree.path, PathBuf::from("/music"));
        assert_eq!(tree.total_tracks, 4);
        assert_eq!(tree.total_duration, Duration::from_secs(400));
        let names: Vec<&str> = tree
            .children
            .iter()
            .map(|child| child.name.as_str())
            .collect();
        assert_eq!(names, ["jazz", "rock"]);
        let rock = tree.find(Path::new("/music/rock")).unwrap();
        assert!(rock.tracks.is_empty());
        assert_eq!(rock.children.len(), 2);
        let a = tree.find(Path::new("/music/rock/a")).unwrap();
        assert_eq!(a.tracks.len(), 2);
        assert!(tree.find(Path::new("/elsewhere")).is_none());
        assert!(folder_tree(&Library::default()).is_none());
    }

    #[test]
    fn compilations_by_flag_or_name() {
        let mut tracks = vec![
            track(1, "/m/1.flac", "", None),
            track(2, "/m/2.flac", "", None),
        ];
        tracks[1].album_artist = "Various Artists".into();
        tracks[1].album = "Hits".into();
        let library = Library::new(tracks);
        let found = compilations(&library);
        assert_eq!(found.len(), 1);
        assert_eq!(&*library.albums[found[0].0].title, "Hits");
    }
}

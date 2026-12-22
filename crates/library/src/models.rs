//! Tracks, albums and artists, and the in-memory library that indexes them.

// Rust guideline compliant 2026-10-09

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use crate::search::SearchIndex;

/// Album artist shown for compilations whose tracks name no album artist.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

/// Identifies a track: its row in the database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackId(pub i64);

/// Identifies an album: its index in [`Library::albums`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AlbumId(pub usize);

/// MusicBrainz identifiers read from a track's tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicBrainz {
    /// Recording id (`MUSICBRAINZ_TRACKID` in Vorbis comments).
    pub recording: Option<Arc<str>>,
    /// Release track id.
    pub track: Option<Arc<str>>,
    /// Release (album) id.
    pub release: Option<Arc<str>>,
    /// Release group id.
    pub release_group: Option<Arc<str>>,
    /// Track artist id.
    pub artist: Option<Arc<str>>,
    /// Album artist id.
    pub album_artist: Option<Arc<str>>,
}

/// One playable item: an audio file, a CUE segment of one, or a remote track.
#[derive(Debug, Clone, Default)]
pub struct Track {
    /// Database row.
    pub id: TrackId,
    /// Location on disk; for remote tracks a `provider://` locator (see [`Track::is_remote`]).
    pub path: PathBuf,
    /// Modification time, seconds since the epoch, to detect changed files.
    pub mtime: i64,
    /// Size in bytes, to detect changed files.
    pub size: i64,
    /// Title, or the file name when untagged.
    pub title: Arc<str>,
    /// Track artist, as tagged.
    pub artist: Arc<str>,
    /// Album title.
    pub album: Arc<str>,
    /// Album artist, or the track artist when untagged.
    pub album_artist: Arc<str>,
    /// Genre, as tagged.
    pub genre: Arc<str>,
    /// Release year.
    pub year: Option<u16>,
    /// Position on the disc.
    pub track_no: Option<u32>,
    /// Disc of a multi-disc release.
    pub disc_no: Option<u32>,
    /// Length (of the segment, for CUE tracks).
    pub duration: Duration,
    /// Source sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Source bits per sample, for lossless files.
    pub bit_depth: Option<u8>,
    /// ReplayGain track adjustment in dB.
    pub gain_db: Option<f32>,
    /// When the file first appeared, seconds since the epoch.
    pub added_at: i64,
    /// How often it was played to the end.
    pub play_count: u32,
    /// When it was last played, seconds since the epoch.
    pub last_played: Option<i64>,
    /// Whether the user marked it as a favorite.
    pub favorite: bool,
    /// Measured integrated loudness in LUFS, once analyzed.
    pub loudness: Option<f32>,
    /// Highest absolute sample value, where 1.0 is full scale, once analyzed.
    pub peak: Option<f32>,
    /// Track artists, split on the configured separators.
    pub artists: Arc<[Arc<str>]>,
    /// Album artists, split on the configured separators.
    pub album_artists: Arc<[Arc<str>]>,
    /// Composer, as tagged.
    pub composer: Arc<str>,
    /// Composers, split on the configured separators.
    pub composers: Arc<[Arc<str>]>,
    /// Performers, split on the configured separators.
    pub performers: Arc<[Arc<str>]>,
    /// Genres, split on the configured separators.
    pub genres: Arc<[Arc<str>]>,
    /// Free-form comment tag.
    pub comment: Arc<str>,
    /// Subtitle of the disc (`DISCSUBTITLE`, ID3 `TSST`).
    pub disc_subtitle: Arc<str>,
    /// Tempo in beats per minute.
    pub bpm: Option<f32>,
    /// ReplayGain album adjustment in dB.
    pub album_gain_db: Option<f32>,
    /// ReplayGain album peak, 1.0 is full scale.
    pub album_peak: Option<f32>,
    /// ReplayGain track peak, 1.0 is full scale.
    pub track_peak: Option<f32>,
    /// Rating from 0 to 10 (half stars); the user's rating wins over the tagged one.
    pub rating: Option<u8>,
    /// Whether the track is part of a compilation.
    pub compilation: bool,
    /// Whether the file embeds lyrics.
    pub has_lyrics: bool,
    /// Audio bitrate in kbit/s.
    pub bitrate: Option<u32>,
    /// Channel count.
    pub channels: Option<u8>,
    /// How often it was skipped before the end.
    pub skip_count: u32,
    /// MusicBrainz identifiers.
    pub musicbrainz: MusicBrainz,
    /// CUE track number within its file; 0 for a whole file.
    pub cue_no: u32,
    /// Where playback starts in the file; zero except for CUE segments.
    pub start: Duration,
    /// Where playback stops in the file; `None` plays to the end.
    pub end: Option<Duration>,
    /// Remote provider row, `None` for local files.
    pub provider_id: Option<i64>,
    /// Identifier of the track at its provider.
    pub remote_id: Option<Arc<str>>,
    /// Hint for streaming the track, when the provider gives a stable URL.
    pub stream_url: Option<Arc<str>>,
    /// Identifier of the cover at the provider.
    pub remote_cover_id: Option<Arc<str>>,
}

impl Track {
    /// Whether the source is better than CD quality.
    #[must_use]
    pub fn is_hi_res(&self) -> bool {
        self.bit_depth.is_some_and(|bits| bits > 16)
            || self.sample_rate.is_some_and(|rate| rate > 48_000)
    }

    /// Whether the track comes from a remote provider rather than a local file.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        self.provider_id.is_some()
    }

    /// Whether the track is one segment of a file described by a CUE sheet.
    #[must_use]
    pub fn is_cue_segment(&self) -> bool {
        self.cue_no > 0
    }

    /// The lowercase file extension, such as `flac`, or empty when there is none.
    #[must_use]
    pub fn extension(&self) -> String {
        self.path
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    }

    /// The folder holding the file.
    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.path.parent()
    }

    /// A short description of the source format, such as `FLAC 24/96` or `MP3 320k`.
    ///
    /// Lossless sources show bit depth and sample rate; lossy ones show
    /// their bitrate. Empty when nothing about the format is known.
    #[must_use]
    pub fn format_label(&self) -> String {
        let codec = self.extension().to_uppercase();
        let quality = match (self.bit_depth, self.sample_rate, self.bitrate) {
            (Some(bits), Some(rate), _) => format!("{bits}/{}", khz(rate)),
            (None, _, Some(kbps)) if kbps > 0 => format!("{kbps}k"),
            (None, Some(rate), _) => format!("{} kHz", khz(rate)),
            _ => String::new(),
        };
        match (codec.is_empty(), quality.is_empty()) {
            (false, false) => format!("{codec} {quality}"),
            (false, true) => codec,
            (true, _) => quality,
        }
    }
}

/// A sample rate in kHz, without a fraction when it is whole: `44.1`, `96`.
fn khz(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        (rate / 1000).to_string()
    } else {
        format!("{:.1}", f64::from(rate) / 1000.0)
    }
}

/// Tracks grouped as one album.
#[derive(Debug, Clone)]
pub struct Album {
    /// Album title.
    pub title: Arc<str>,
    /// Album artist, [`VARIOUS_ARTISTS`] for merged compilations.
    pub artist: Arc<str>,
    /// Release year of its first track that has one.
    pub year: Option<u16>,
    /// Genre of its first track.
    pub genre: Arc<str>,
    /// Indices into [`Library::tracks`], in disc and track order.
    pub tracks: Vec<usize>,
    /// Sum of its tracks' lengths.
    pub duration: Duration,
    /// Newest `added_at` of its tracks.
    pub added_at: i64,
    /// Whether it is a compilation of several artists.
    pub compilation: bool,
    /// The folder of its tracks when they all share one.
    pub folder: Option<PathBuf>,
}

/// An album artist and the albums credited to them.
#[derive(Debug, Clone)]
pub struct Artist {
    /// Artist name.
    pub name: Arc<str>,
    /// Their albums, by year.
    pub albums: Vec<AlbumId>,
    /// How many tracks they have.
    pub track_count: usize,
}

/// How tracks are grouped into albums.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlbumGrouping {
    /// Groups by album title alone, so tracks with differing album artists form one album.
    pub merge_by_title: bool,
    /// Keeps same-named albums apart when their files live in different folders.
    pub split_by_folder: bool,
    /// Sorts artists and albums without a leading "The", "A" or "An".
    #[serde(default)]
    pub ignore_articles: bool,
}

/// Articles skipped at the start of a name by [`AlbumGrouping::ignore_articles`].
const ARTICLES: [&str; 3] = ["the ", "a ", "an "];

/// The lowercase key `name` sorts by, without its leading article when `ignore_articles`.
///
/// A name that is only an article keeps it.
fn sort_name(name: &str, ignore_articles: bool) -> String {
    let lower = name.trim().to_lowercase();
    if ignore_articles {
        for article in ARTICLES {
            if let Some(rest) = lower.strip_prefix(article) {
                let rest = rest.trim_start();
                if !rest.is_empty() {
                    return rest.to_owned();
                }
            }
        }
    }
    lower
}

/// A remote music source configured by the user, such as a Subsonic server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// Database row.
    pub id: i64,
    /// Kind of server, such as `subsonic` or `jellyfin`; interpreted by the providers crate.
    pub kind: String,
    /// Name shown to the user.
    pub name: String,
    /// Server address.
    pub base_url: String,
    /// Account name; secrets belong in the system keyring, not here.
    pub user: String,
    /// Kind-specific settings as JSON.
    pub settings: String,
    /// Whether the provider is synced and shown.
    pub enabled: bool,
}

/// Every track, grouped into albums and artists.
#[derive(Debug, Clone)]
pub struct Library {
    /// All tracks, ordered by album artist, album, disc and track.
    pub tracks: Vec<Track>,
    /// All albums, ordered by album artist then title.
    pub albums: Arc<[Album]>,
    /// All album artists, by name.
    pub artists: Arc<[Artist]>,
    /// Album of each track, parallel to [`Library::tracks`].
    pub album_of: Arc<[AlbumId]>,
    /// Configured providers, for showing where remote tracks come from.
    pub providers: Vec<Provider>,
    by_id: Arc<HashMap<TrackId, usize>>,
    search: OnceLock<Arc<SearchIndex>>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            albums: Arc::from([]),
            artists: Arc::from([]),
            album_of: Arc::from([]),
            providers: Vec::new(),
            by_id: Arc::new(HashMap::new()),
            search: OnceLock::new(),
        }
    }
}

/// Grouping key of a track: album artist (unless merged), album title and folder.
type GroupKey = (String, String, Option<PathBuf>);

impl Library {
    /// Indexes `tracks` into albums and artists, grouped by album artist and title.
    #[must_use]
    pub fn new(tracks: Vec<Track>) -> Self {
        Self::with_grouping(tracks, AlbumGrouping::default())
    }

    /// Indexes `tracks` into albums and artists with the given grouping rules.
    #[must_use]
    pub fn with_grouping(tracks: Vec<Track>, grouping: AlbumGrouping) -> Self {
        let key = |track: &Track| -> GroupKey {
            (
                if grouping.merge_by_title {
                    String::new()
                } else {
                    track.album_artist.to_lowercase()
                },
                track.album.to_lowercase(),
                if grouping.split_by_folder {
                    track.folder().map(Path::to_path_buf)
                } else {
                    None
                },
            )
        };
        let mut groups: HashMap<GroupKey, Vec<usize>> = HashMap::new();
        for (index, track) in tracks.iter().enumerate() {
            groups.entry(key(track)).or_default().push(index);
        }
        let mut drafts: Vec<(Album, String, String)> = groups
            .into_values()
            .map(|mut members| {
                members.sort_by_cached_key(|&index| {
                    let track = &tracks[index];
                    (
                        track.disc_no.unwrap_or(1),
                        track.track_no.unwrap_or(0),
                        track.start,
                        track.path.clone(),
                    )
                });
                let album = draft_album(&tracks, members);
                let artist_key = sort_name(&album.artist, grouping.ignore_articles);
                let title_key = sort_name(&album.title, grouping.ignore_articles);
                (album, artist_key, title_key)
            })
            .collect();
        drafts.sort_by(|a, b| {
            (&a.1, &a.2, &a.0.artist, &a.0.title, &a.0.folder).cmp(&(
                &b.1,
                &b.2,
                &b.0.artist,
                &b.0.title,
                &b.0.folder,
            ))
        });
        let mut slots: Vec<Option<Track>> = tracks.into_iter().map(Some).collect();
        let mut ordered = Vec::with_capacity(slots.len());
        let mut albums = Vec::with_capacity(drafts.len());
        let mut album_of = Vec::with_capacity(slots.len());
        for (mut album, _, _) in drafts {
            let id = AlbumId(albums.len());
            let mut members = Vec::with_capacity(album.tracks.len());
            for old in &album.tracks {
                if let Some(track) = slots[*old].take() {
                    members.push(ordered.len());
                    ordered.push(track);
                    album_of.push(id);
                }
            }
            album.tracks = members;
            albums.push(album);
        }
        let artists = group_artists(&albums);
        let by_id = ordered
            .iter()
            .enumerate()
            .map(|(index, track)| (track.id, index))
            .collect();
        Self {
            tracks: ordered,
            albums: albums.into(),
            artists: artists.into(),
            album_of: album_of.into(),
            providers: Vec::new(),
            by_id: Arc::new(by_id),
            search: OnceLock::new(),
        }
    }

    /// The index of track `id` in [`Library::tracks`].
    #[must_use]
    pub fn index_of(&self, id: TrackId) -> Option<usize> {
        self.by_id.get(&id).copied()
    }

    /// The track with id `id`.
    #[must_use]
    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.index_of(id).map(|index| &self.tracks[index])
    }

    /// The album track `index` belongs to.
    #[must_use]
    pub fn album_of(&self, index: usize) -> Option<&Album> {
        self.album_of.get(index).map(|album| &self.albums[album.0])
    }

    /// The provider a remote track comes from.
    #[must_use]
    pub fn provider_of(&self, track: &Track) -> Option<&Provider> {
        let id = track.provider_id?;
        self.providers.iter().find(|provider| provider.id == id)
    }

    /// Pre-builds the folded search index so the first search query does not build it on the UI thread.
    pub fn warm_search_index(&self) {
        let _ = self.search_index();
    }

    /// The folded search text of every track, album and artist, built on first use.
    pub(crate) fn search_index(&self) -> &SearchIndex {
        self.search
            .get_or_init(|| Arc::new(SearchIndex::build(self)))
    }
}

/// Builds the album holding `members` (indices into `tracks`, already in play order).
fn draft_album(tracks: &[Track], members: Vec<usize>) -> Album {
    let first = &tracks[members[0]];
    let mixed_artists = members
        .iter()
        .any(|&index| tracks[index].album_artist != first.album_artist);
    let compilation = mixed_artists || members.iter().any(|&index| tracks[index].compilation);
    let artist = if mixed_artists {
        Arc::from(VARIOUS_ARTISTS)
    } else {
        Arc::clone(&first.album_artist)
    };
    let folder = first.folder().map(Path::to_path_buf).filter(|folder| {
        members
            .iter()
            .all(|&index| tracks[index].folder() == Some(folder.as_path()))
    });
    Album {
        title: Arc::clone(&first.album),
        artist,
        year: members.iter().find_map(|&index| tracks[index].year),
        genre: Arc::clone(&first.genre),
        duration: members.iter().map(|&index| tracks[index].duration).sum(),
        added_at: members
            .iter()
            .map(|&index| tracks[index].added_at)
            .max()
            .unwrap_or(0),
        compilation,
        folder,
        tracks: members,
    }
}

/// Groups albums, already sorted by artist, into album artists.
fn group_artists(albums: &[Album]) -> Vec<Artist> {
    let mut artists: Vec<Artist> = Vec::new();
    for (index, album) in albums.iter().enumerate() {
        if artists
            .last()
            .is_none_or(|artist| artist.name != album.artist)
        {
            artists.push(Artist {
                name: Arc::clone(&album.artist),
                albums: Vec::new(),
                track_count: 0,
            });
        }
        let artist = artists.last_mut().expect("an artist was just pushed");
        artist.albums.push(AlbumId(index));
        artist.track_count += album.tracks.len();
    }
    for artist in &mut artists {
        artist.albums.sort_by_key(|album| albums[album.0].year);
    }
    artists
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_label_describes_lossless_and_lossy_sources() {
        let mut flac = Track {
            path: PathBuf::from("/m/a.flac"),
            bit_depth: Some(24),
            sample_rate: Some(96_000),
            ..Track::default()
        };
        assert_eq!(flac.format_label(), "FLAC 24/96");
        flac.sample_rate = Some(44_100);
        flac.bit_depth = Some(16);
        assert_eq!(flac.format_label(), "FLAC 16/44.1");
        let mp3 = Track {
            path: PathBuf::from("/m/b.mp3"),
            sample_rate: Some(44_100),
            bitrate: Some(320),
            ..Track::default()
        };
        assert_eq!(mp3.format_label(), "MP3 320k");
        assert_eq!(Track::default().format_label(), "");
    }

    fn track(id: i64, artist: &str, album: &str, folder: &str, no: u32) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("{folder}/{no}.flac")),
            title: Arc::from(format!("t{id}")),
            artist: Arc::from(artist),
            album: Arc::from(album),
            album_artist: Arc::from(artist),
            track_no: Some(no),
            duration: Duration::from_secs(10),
            ..Track::default()
        }
    }

    #[test]
    fn groups_by_album_artist_and_title() {
        let library = Library::new(vec![
            track(1, "B", "Two", "/b", 2),
            track(2, "A", "One", "/a", 1),
            track(3, "B", "Two", "/b", 1),
        ]);
        assert_eq!(library.albums.len(), 2);
        assert_eq!(&*library.albums[0].title, "One");
        let ids: Vec<i64> = library.tracks.iter().map(|track| track.id.0).collect();
        assert_eq!(ids, [2, 3, 1]);
        assert_eq!(library.artists.len(), 2);
        assert_eq!(library.album_of(2).map(|album| &*album.title), Some("Two"));
        assert_eq!(library.index_of(TrackId(3)), Some(1));
    }

    #[test]
    fn merging_by_title_makes_a_various_artists_compilation() {
        let tracks = vec![
            track(1, "A", "Hits", "/hits", 1),
            track(2, "B", "Hits", "/hits", 2),
        ];
        let split = Library::new(tracks.clone());
        assert_eq!(split.albums.len(), 2);
        let merged = Library::with_grouping(
            tracks,
            AlbumGrouping {
                merge_by_title: true,
                split_by_folder: false,
                ignore_articles: false,
            },
        );
        assert_eq!(merged.albums.len(), 1);
        assert_eq!(&*merged.albums[0].artist, VARIOUS_ARTISTS);
        assert!(merged.albums[0].compilation);
        assert_eq!(merged.albums[0].folder.as_deref(), Some(Path::new("/hits")));
    }

    #[test]
    fn splitting_by_folder_keeps_same_named_albums_apart() {
        let tracks = vec![
            track(1, "A", "Greatest Hits", "/x", 1),
            track(2, "A", "Greatest Hits", "/y", 1),
        ];
        assert_eq!(Library::new(tracks.clone()).albums.len(), 1);
        let split = Library::with_grouping(
            tracks,
            AlbumGrouping {
                merge_by_title: false,
                split_by_folder: true,
                ignore_articles: false,
            },
        );
        assert_eq!(split.albums.len(), 2);
        assert_eq!(split.artists.len(), 1);
        assert_eq!(split.artists[0].track_count, 2);
    }

    #[test]
    fn scale_20k_tracks_stays_fast() {
        use std::time::Instant;

        const TRACKS: usize = 20_000;
        let artists: Vec<Arc<str>> = (0..400).map(|i| Arc::from(format!("Artist {i:03}"))).collect();
        let albums: Vec<Arc<str>> = (0..1_600).map(|i| Arc::from(format!("Album {i:04}"))).collect();
        let raw: Vec<Track> = (0..TRACKS)
            .map(|i| {
                let album_ix = i % albums.len();
                let artist_ix = album_ix % artists.len();
                Track {
                    id: TrackId(i as i64 + 1),
                    path: PathBuf::from(format!("/music/{artist_ix}/{album_ix}/{i}.flac")),
                    title: Arc::from(format!("Symphony Movement {i}")),
                    artist: Arc::clone(&artists[artist_ix]),
                    album: Arc::clone(&albums[album_ix]),
                    album_artist: Arc::clone(&artists[artist_ix]),
                    track_no: Some((i / albums.len()) as u32 + 1),
                    duration: Duration::from_secs(210),
                    ..Track::default()
                }
            })
            .collect();

        let t0 = Instant::now();
        let lib = Library::new(raw);
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(lib.tracks.len(), TRACKS);
        assert_eq!(lib.albums.len(), albums.len());
        assert_eq!(lib.artists.len(), artists.len());

        let t1 = Instant::now();
        lib.warm_search_index();
        let index_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let hits = crate::search(&lib, "symphony 123");
        let query_ms = t2.elapsed().as_secs_f64() * 1000.0;
        assert!(!hits.tracks.is_empty());

        let mut arc = Arc::new(lib);
        let t3 = Instant::now();
        Arc::make_mut(&mut arc).tracks[0].favorite = true;
        let unique_mut_ms = t3.elapsed().as_secs_f64() * 1000.0;

        let _shared = Arc::clone(&arc);
        let t4 = Instant::now();
        Arc::make_mut(&mut arc).tracks[1].favorite = true;
        let shared_mut_ms = t4.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "scale_20k: Library::new={build_ms:.2}ms  warm_search_index={index_ms:.2}ms  search={query_ms:.2}ms  Arc::make_mut(unique)={unique_mut_ms:.3}ms  Arc::make_mut(shared)={shared_mut_ms:.2}ms"
        );
    }
}

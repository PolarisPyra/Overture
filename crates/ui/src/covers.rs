//! Album covers decoded off the main thread and cached as GPU-ready images.
//!
//! A cover is identified by the first track of its album and the edge it is
//! decoded at. GPUI's asset cache runs each decode once on its background pool
//! and redraws the view that asked when it is ready, so scrolling never waits
//! on a disk read. Card and large covers are evicted least recently used first, so a long
//! scroll through a big library keeps GPU memory bounded.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use gpui::{App, Asset, Global, RenderImage, Window};
use image::{Frame, RgbaImage};
use overture_library::{Library, load_cover};

/// How sharp a cover is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quality {
    /// For rows, the player bar and avatars up to 48 px.
    Thumb,
    /// For shelf cards drawn up to 160 px, such as the home rows.
    Card,
    /// For grid cards, heroes and the coverflow.
    Large,
    /// For grid cards drawn wider than [`Quality::Large`] holds sharply, such as
    /// a five-column grid on a 4K display.
    Full,
}

impl Quality {
    /// Edge in physical pixels, enough for a 2× display at the largest logical size it is drawn.
    fn edge(self) -> u32 {
        match self {
            Self::Thumb => 112,
            Self::Card => 320,
            Self::Large => 480,
            Self::Full => 960,
        }
    }

    /// The least sharp quality that still fills `edge` physical pixels.
    #[must_use]
    pub fn for_physical_edge(edge: f32) -> Self {
        [Self::Thumb, Self::Card, Self::Large]
            .into_iter()
            .find(|quality| edge <= quality.edge() as f32)
            .unwrap_or(Self::Full)
    }
    /// Whether covers this sharp count against [`LARGE_KEPT`] and [`REVEALS_PER_FRAME`].
    ///
    /// Thumbnails are small enough to keep all of and to upload many per frame.
    fn is_budgeted(self) -> bool {
        self != Self::Thumb
    }
}

/// Large covers kept decoded at once, up to about 900 KiB each; a full
/// cover counts as four, a card cover as one.
const LARGE_KEPT: usize = 240;

/// Card and large covers allowed to appear for the first time in one frame.
///
/// A cover's first paint copies it into the GPU atlas, about 0.3 ms each. A page of
/// covers that were decoded off screen (an albums grid opened for the first time)
/// would otherwise all upload in one frame and overrun the 8.3 ms budget of 120 Hz;
/// past this many, the rest keep their placeholder and appear over the next frames.
/// A full cover counts as four.
const REVEALS_PER_FRAME: usize = 4;

/// What a cover is loaded from: an audio file of the album and the decoded edge.
type Key = (PathBuf, u32);

/// How many large covers `key` weighs in memory and upload time, at least one.
fn weight(key: &Key) -> usize {
    let edge = key.1 as usize;
    (edge * edge).div_ceil(480 * 480).max(1)
}

/// Decodes a cover on GPUI's background pool.
enum CoverAsset {}

impl Asset for CoverAsset {
    type Source = Key;
    type Output = Option<Arc<RenderImage>>;

    #[expect(
        clippy::manual_async_fn,
        reason = "GPUI's Asset trait requires an impl Future return type"
    )]
    fn load(
        source: Self::Source,
        _cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            let (path, edge) = source;
            let cover = load_cover(&path, edge);
            crate::startup::cover_decoded();
            let cover = cover?;
            let pixels = RgbaImage::from_raw(cover.size, cover.size, cover.bgra)?;
            Some(Arc::new(RenderImage::new([Frame::new(pixels)])))
        }
    }
}

/// Use order of the card and large covers, for eviction.
#[derive(Default)]
struct Recent {
    tick: u64,
    used: HashMap<Key, u64>,
    /// Total [`weight`] of the covers in `used`.
    weight: usize,
}

impl Global for Recent {}

/// Card and large covers already painted, and how many first paints this frame allowed.
#[derive(Default)]
struct Reveals {
    shown: HashSet<Key>,
    this_frame: usize,
}

impl Global for Reveals {}

/// Whether `key` may be painted now, counting it against this frame's reveals.
///
/// A cover held back schedules another frame for the calling view.
fn reveal(key: &Key, window: &mut Window, cx: &mut App) -> bool {
    let reveals = cx.default_global::<Reveals>();
    if reveals.shown.contains(key) {
        return true;
    }
    let weight = weight(key);
    // A heavy cover still goes first in a frame of its own.
    if reveals.this_frame > 0 && reveals.this_frame + weight > REVEALS_PER_FRAME {
        window.request_animation_frame();
        return false;
    }
    if reveals.this_frame == 0 {
        window.on_next_frame(|_, cx| cx.default_global::<Reveals>().this_frame = 0);
    }
    reveals.this_frame += weight;
    reveals.shown.insert(key.clone());
    true
}

/// What to show in an artwork slot.
#[derive(Debug)]
pub enum Artwork {
    /// A background decode is in progress.
    Loading,
    /// The album has no usable cover.
    Missing,
    /// The decoded cover image.
    Ready(Arc<RenderImage>),
}

/// The cover of album `album` at `quality`, or `None` while it decodes or when it has none.
///
/// The calling view is redrawn once the cover is ready.
pub fn album_cover(
    library: &Library,
    album: usize,
    quality: Quality,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    match album_artwork(library, album, quality, window, cx) {
        Artwork::Ready(image) => Some(image),
        Artwork::Loading | Artwork::Missing => None,
    }
}

/// Distinguishes a pending cover request from an album without usable art.
pub fn album_artwork(
    library: &Library,
    album: usize,
    quality: Quality,
    window: &mut Window,
    cx: &mut App,
) -> Artwork {
    let Some(key) = key(library, album, quality) else {
        return Artwork::Missing;
    };
    let image = window.use_asset::<CoverAsset>(&key, cx);
    let revealed = match &image {
        Some(Some(_)) if quality.is_budgeted() => reveal(&key, window, cx),
        _ => true,
    };
    if quality.is_budgeted() {
        touch(key, cx);
    }
    match image {
        None => Artwork::Loading,
        Some(Some(_)) if !revealed => Artwork::Loading,
        Some(None) => Artwork::Missing,
        Some(Some(image)) => Artwork::Ready(image),
    }
}

/// Draw the same file used to color the progress bar, outside the grid upload budget.
pub(crate) fn player_cover(
    path: &std::path::Path,
    quality: Quality,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let key = (path.to_path_buf(), quality.edge());
    let image = window.use_asset::<CoverAsset>(&key, cx);
    if quality.is_budgeted() {
        touch(key, cx);
    }
    image.flatten()
}

/// The cover of the album holding track `track`.
pub fn track_cover(
    library: &Library,
    track: usize,
    quality: Quality,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let album = library.album_of.get(track)?.0;
    album_cover(library, album, quality, window, cx)
}

/// Starts decoding the cover of `album` so it is ready when it scrolls into view.
pub fn preload(library: &Library, album: usize, quality: Quality, cx: &mut App) {
    if let Some(key) = key(library, album, quality) {
        let _ = cx.fetch_asset::<CoverAsset>(&key);
        if quality.is_budgeted() {
            touch(key, cx);
        }
    }
}

fn key(library: &Library, album: usize, quality: Quality) -> Option<Key> {
    let first = *library.albums.get(album)?.tracks.first()?;
    Some((library.tracks[first].path.clone(), quality.edge()))
}

/// Drops the decoded covers loaded from `paths`, so the next paint reads them again.
///
/// Called after the app rewrites the art of those files.
pub fn forget(paths: &[PathBuf], cx: &mut App) {
    for path in paths {
        for quality in [Quality::Thumb, Quality::Card, Quality::Large, Quality::Full] {
            let key = (path.clone(), quality.edge());
            let recent = cx.default_global::<Recent>();
            if recent.used.remove(&key).is_some() {
                recent.weight -= weight(&key);
            }
            cx.default_global::<Reveals>().shown.remove(&key);
            if let Some(Some(image)) = cx.fetch_asset::<CoverAsset>(&key) {
                cx.drop_image(image, None);
            }
            cx.remove_asset::<CoverAsset>(&key);
        }
    }
    cx.refresh_windows();
}

/// Marks `key` as just used and evicts the least recently used cover beyond [`LARGE_KEPT`].
fn touch(key: Key, cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    recent.tick += 1;
    let tick = recent.tick;
    let added = weight(&key);
    if recent.used.insert(key, tick).is_none() {
        recent.weight += added;
    }
    loop {
        let recent = cx.default_global::<Recent>();
        if recent.weight <= LARGE_KEPT {
            return;
        }
        let Some(oldest) = recent
            .used
            .iter()
            .min_by_key(|(_, used)| **used)
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        recent.used.remove(&oldest);
        recent.weight -= weight(&oldest);
        cx.default_global::<Reveals>().shown.remove(&oldest);
        if let Some(Some(image)) = cx.fetch_asset::<CoverAsset>(&oldest) {
            cx.drop_image(image, None);
        }
        cx.remove_asset::<CoverAsset>(&oldest);
    }
}

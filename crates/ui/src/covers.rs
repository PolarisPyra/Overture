//! Album covers decoded off the main thread and cached as GPU-ready images.
//!
//! A cover is identified by the first track of its album and the edge it is
//! decoded at. GPUI's asset cache runs each decode once on its background pool
//! and redraws the view that asked when it is ready, so scrolling never waits
//! on a disk read. Covers not drawn in the current frame are evicted least recently
//! used first once they pass [`BYTES_KEPT`], so a long scroll through a big library
//! keeps both main and GPU memory bounded while keeping active pages hot across
//! navigation.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use gpui::{App, Asset, Global, RenderImage, Window, WindowId};
use image::{Frame, RgbaImage};
use overture_library::{Library, invalidate_cover_cache, load_cover};

/// How sharp a cover is decoded: an edge in physical pixels, one rung of [`rung`].
///
/// Covers are decoded at the size they are drawn, rounded up to the next rung,
/// rather than at a few fixed sizes: a 180 px card no longer holds a 320 px
/// decode, three times the pixels, and a 40 px row thumbnail no longer holds 112 px.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Quality(u16);

impl Quality {
    /// Just enough for a slot `edge` logical pixels wide in `window`.
    #[must_use]
    pub fn fit(edge: f32, window: &Window) -> Self {
        Self::for_physical_edge(edge * window.scale_factor())
    }

    /// Just enough for a slot `edge` physical pixels wide.
    #[must_use]
    pub fn for_physical_edge(edge: f32) -> Self {
        Self(rung(edge))
    }

    /// How many covers this sharp fit in [`BYTES_KEPT`] off screen.
    #[must_use]
    pub fn kept(self) -> usize {
        let edge = self.edge() as usize;
        BYTES_KEPT / (edge * edge * 4).max(1)
    }

    /// Edge in physical pixels the cover is decoded at.
    fn edge(self) -> u32 {
        u32::from(self.0)
    }

    /// Whether covers this sharp count against [`REVEALS_PER_FRAME`].
    ///
    /// Row thumbnails are small enough to upload many per frame.
    fn is_budgeted(self) -> bool {
        self.edge() > THUMB_EDGE
    }
}

/// Edge up to which a cover is a row thumbnail: 48 px rows on a 2× display, plus a rung.
const THUMB_EDGE: u32 = 112;

/// Smallest edge a fitted cover is decoded at, in physical pixels.
const MIN_EDGE: f32 = 32.0;
/// Largest edge a fitted cover is decoded at; a cover drawn wider is stretched.
const MAX_EDGE: f32 = 2048.0;
/// Rungs per doubling of the edge; four makes each rung about 19% wider than the last.
///
/// Finer rungs waste fewer pixels; coarser ones decode again less often while a
/// window is resized. At four, a cover holds at most 41% more pixels than drawn.
const RUNGS_PER_OCTAVE: f32 = 4.0;

/// `edge` rounded up to the next rung of a geometric ladder from [`MIN_EDGE`].
fn rung(edge: f32) -> u16 {
    let edge = edge.clamp(MIN_EDGE, MAX_EDGE);
    // The small epsilon keeps an edge sitting on a rung from rounding up a step.
    let steps = ((edge / MIN_EDGE).log2() * RUNGS_PER_OCTAVE - 1e-3)
        .ceil()
        .max(0.0);
    let fitted = (MIN_EDGE * (steps / RUNGS_PER_OCTAVE).exp2()).round();
    // Both bounds are well inside u16.
    fitted.min(MAX_EDGE) as u16
}

/// Bytes of decoded covers kept beyond those on screen.
///
/// Covers on screen are never evicted, so this bounds covers kept hot across
/// page switches and scrolling back: ~500 grid cards at 256 px or ~200 at 384 px
/// plus thousands of row thumbnails, keeping navigation instantaneous while
/// still bounding RAM and GPU atlas usage on massive libraries.
const BYTES_KEPT: usize = 128 * 1024 * 1024;

/// Card and large covers allowed to appear for the first time in one frame.
///
/// A cover's first paint copies it into the GPU atlas (~0.1–0.2 ms each on
/// modern Vulkan GPUs). Allowing 16 per frame fills an entire visible grid in
/// 2–3 frames while keeping frame time within the 8.33 ms 120 Hz budget.
const REVEALS_PER_FRAME: usize = 16;

/// Compact copyable cache key for UI bookkeeping (zero heap allocations per draw).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CoverKey {
    path_id: u32,
    edge: u16,
}

/// Asset key passed into GPUI's `Asset` cache: `Arc<PathBuf>` avoids cloning paths.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AssetKey {
    path: Arc<PathBuf>,
    edge: u32,
}

/// How many large covers `key` weighs in upload time, at least one.
fn weight(key: CoverKey) -> usize {
    let edge = usize::from(key.edge);
    (edge * edge).div_ceil(480 * 480).max(1)
}

/// Bytes the decoded cover `key` takes at most, four per pixel.
fn bytes(key: CoverKey) -> usize {
    let edge = usize::from(key.edge);
    edge * edge * 4
}

/// Admits a bounded number of concurrent cover decodes scaled to CPU cores.
fn decode_slots() -> &'static smol::lock::Semaphore {
    static SLOTS: OnceLock<smol::lock::Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| {
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4);
        smol::lock::Semaphore::new((cpus / 2).clamp(4, 8))
    })
}

/// Decodes a cover on GPUI's background pool.
enum CoverAsset {}

impl Asset for CoverAsset {
    type Source = AssetKey;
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
            let cover = {
                let _turn = decode_slots().acquire().await;
                load_cover(&source.path, source.edge)
            };
            crate::startup::cover_decoded();
            let cover = cover?;
            let pixels = RgbaImage::from_raw(cover.size, cover.size, cover.bgra)?;
            Some(Arc::new(RenderImage::new([Frame::new(pixels)])))
        }
    }
}

/// Use order of the decoded covers, path interning, and per-path edge index.
#[derive(Default)]
struct Recent {
    tick: u64,
    used: HashMap<CoverKey, u64>,
    /// Edges currently cached for each interned `path_id`, for O(1) `stand_in` lookups.
    by_path: HashMap<u32, Vec<u16>>,
    /// Total [`bytes`] of the covers in `used`.
    bytes: usize,
    /// Covers each window asked for during the draw in progress.
    drawing: HashMap<WindowId, HashSet<CoverKey>>,
    /// Covers each window drew last; these are on screen and never evicted.
    shown: HashMap<WindowId, HashSet<CoverKey>>,
    /// Path interner mapping audio paths to dense `u32` IDs without allocating on hits.
    path_to_id: HashMap<PathBuf, u32>,
    id_to_path: Vec<Arc<PathBuf>>,
}

impl Recent {
    fn intern(&mut self, path: &Path) -> (u32, Arc<PathBuf>) {
        if let Some(&id) = self.path_to_id.get(path) {
            return (id, Arc::clone(&self.id_to_path[id as usize]));
        }
        let id = self.id_to_path.len() as u32;
        let owned = path.to_path_buf();
        let arc = Arc::new(owned.clone());
        self.path_to_id.insert(owned, id);
        self.id_to_path.push(Arc::clone(&arc));
        (id, arc)
    }

    fn path_for(&self, id: u32) -> Option<Arc<PathBuf>> {
        self.id_to_path.get(id as usize).cloned()
    }
}

impl Global for Recent {}

/// Card and large covers already painted, and how many first paints this frame allowed.
#[derive(Default)]
struct Reveals {
    shown: HashSet<CoverKey>,
    this_frame: usize,
}

impl Global for Reveals {}

/// Whether `key` may be painted now, counting it against this frame's reveals.
///
/// A cover held back schedules another frame for the calling view.
fn reveal(key: CoverKey, window: &mut Window, cx: &mut App) -> bool {
    let reveals = cx.default_global::<Reveals>();
    if reveals.shown.contains(&key) {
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
    reveals.shown.insert(key);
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
    let Some((key, asset_key)) = resolve_keys(library, album, quality, cx) else {
        return Artwork::Missing;
    };
    let image = window.use_asset::<CoverAsset>(&asset_key, cx);
    let revealed = match &image {
        Some(Some(_)) if quality.is_budgeted() => reveal(key, window, cx),
        _ => true,
    };
    drawn(key, window, cx);
    let waiting = image.is_none() || !revealed;
    let stand_in = if waiting {
        stand_in(key, window, cx)
    } else {
        None
    };
    touch(key, cx);
    if let Some(image) = stand_in {
        return Artwork::Ready(image);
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
    path: &Path,
    quality: Quality,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let (path_id, path_arc) = cx.default_global::<Recent>().intern(path);
    let key = CoverKey {
        path_id,
        edge: quality.0,
    };
    let asset_key = AssetKey {
        path: path_arc,
        edge: quality.edge(),
    };
    let image = window.use_asset::<CoverAsset>(&asset_key, cx);
    drawn(key, window, cx);
    let stand_in = if image.is_none() {
        stand_in(key, window, cx)
    } else {
        None
    };
    touch(key, cx);
    stand_in.or(image.flatten())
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
    if let Some((key, asset_key)) = resolve_keys(library, album, quality, cx) {
        let _ = cx.fetch_asset::<CoverAsset>(&asset_key);
        touch(key, cx);
    }
}

fn resolve_keys(
    library: &Library,
    album: usize,
    quality: Quality,
    cx: &mut App,
) -> Option<(CoverKey, AssetKey)> {
    let first = *library.albums.get(album)?.tracks.first()?;
    let path = &library.tracks[first].path;
    let (path_id, path_arc) = cx.default_global::<Recent>().intern(path);
    Some((
        CoverKey {
            path_id,
            edge: quality.0,
        },
        AssetKey {
            path: path_arc,
            edge: quality.edge(),
        },
    ))
}

/// Drops the decoded covers loaded from `paths`, so the next paint reads them again.
///
/// Called after the app rewrites the art of those files.
pub fn forget(paths: &[PathBuf], cx: &mut App) {
    invalidate_cover_cache(paths);
    let keys: Vec<CoverKey> = {
        let recent = cx.default_global::<Recent>();
        let mut out = Vec::new();
        for path in paths {
            if let Some(&path_id) = recent.path_to_id.get(path.as_path())
                && let Some(edges) = recent.by_path.get(&path_id)
            {
                for &edge in edges {
                    out.push(CoverKey { path_id, edge });
                }
            }
        }
        out
    };
    for key in keys {
        release(key, cx);
    }
    cx.refresh_windows();
}

/// Drops every decoded cover, for when no window is left to show one.
///
/// An app kept running in the tray has nothing on screen, so holding covers
/// would only pin memory; the next window decodes what it draws again.
pub fn release_all(cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    recent.drawing.clear();
    recent.shown.clear();
    let keys: Vec<CoverKey> = recent.used.keys().copied().collect();
    for key in keys {
        release(key, cx);
    }
}

/// Notes that `window` draws `key` this frame, and evicts once the draw is done.
///
/// Eviction waits for the end of the draw, so every cover of the frame has
/// been asked for by then and none on screen is mistaken for an unused one.
fn drawn(key: CoverKey, window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let recent = cx.default_global::<Recent>();
    let first = recent.drawing.is_empty();
    recent.drawing.entry(id).or_default().insert(key);
    if first {
        cx.defer(evict);
    }
}

/// A decoded copy of the cover in `key` at another edge, drawn while `key` decodes.
///
/// A slot that crosses a [`rung`], as while a window is resized, keeps showing
/// its cover instead of a placeholder. Only copies already painted qualify, so
/// a stand-in never costs an atlas upload of its own.
fn stand_in(key: CoverKey, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let (edges, path_arc) = {
        let recent = cx.default_global::<Recent>();
        let edges: Vec<u16> = recent
            .by_path
            .get(&key.path_id)?
            .iter()
            .copied()
            .filter(|&edge| edge != key.edge)
            .collect();
        if edges.is_empty() {
            return None;
        }
        let path_arc = recent.path_for(key.path_id)?;
        (edges, path_arc)
    };
    let other_edge = {
        let reveals = cx.default_global::<Reveals>();
        edges
            .into_iter()
            .filter(|&edge| {
                u32::from(edge) <= THUMB_EDGE
                    || reveals.shown.contains(&CoverKey {
                        path_id: key.path_id,
                        edge,
                    })
            })
            .min_by_key(|&edge| edge.abs_diff(key.edge))?
    };
    let other_key = CoverKey {
        path_id: key.path_id,
        edge: other_edge,
    };
    let asset_key = AssetKey {
        path: path_arc,
        edge: u32::from(other_edge),
    };
    let image = cx.fetch_asset::<CoverAsset>(&asset_key).flatten()?;
    drawn(other_key, window, cx);
    touch(other_key, cx);
    Some(image)
}

/// Marks `key` as just used.
fn touch(key: CoverKey, cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    recent.tick += 1;
    let tick = recent.tick;
    let added = bytes(key);
    if recent.used.insert(key, tick).is_none() {
        recent.bytes += added;
        let edges = recent.by_path.entry(key.path_id).or_default();
        if !edges.contains(&key.edge) {
            edges.push(key.edge);
        }
    }
}

/// Evicts the least recently used covers beyond [`BYTES_KEPT`] that no window shows.
///
/// A window's covers count as shown until it draws again, so a window that is
/// not redrawn keeps its covers, and a page showing more than the budget never
/// evicts what it draws.
fn evict(cx: &mut App) {
    let open: HashSet<WindowId> = cx
        .windows()
        .iter()
        .map(|window| window.window_id())
        .collect();
    let recent = cx.default_global::<Recent>();
    let drawing = std::mem::take(&mut recent.drawing);
    recent.shown.extend(drawing);
    recent.shown.retain(|id, _| open.contains(id));
    // Everything held, shown or not, fits the budget: nothing to weigh.
    if recent.bytes <= BYTES_KEPT {
        return;
    }
    let shown: HashSet<CoverKey> = recent.shown.values().flatten().copied().collect();
    let mut kept: Vec<(u64, CoverKey)> = recent
        .used
        .iter()
        .filter(|(key, _)| !shown.contains(key))
        .map(|(&key, &used)| (used, key))
        .collect();
    let mut kept_bytes: usize = kept.iter().map(|(_, key)| bytes(*key)).sum();
    if kept_bytes <= BYTES_KEPT {
        return;
    }
    // Oldest first.
    kept.sort_unstable_by_key(|(used, _)| *used);
    for (_, key) in kept {
        if kept_bytes <= BYTES_KEPT {
            break;
        }
        kept_bytes -= bytes(key);
        release(key, cx);
    }
}

/// Frees the decoded cover `key`, on the CPU and in every window's GPU atlas.
fn release(key: CoverKey, cx: &mut App) {
    let path_arc = {
        let recent = cx.default_global::<Recent>();
        if recent.used.remove(&key).is_some() {
            recent.bytes = recent.bytes.saturating_sub(bytes(key));
            if let Some(edges) = recent.by_path.get_mut(&key.path_id) {
                edges.retain(|&e| e != key.edge);
                if edges.is_empty() {
                    recent.by_path.remove(&key.path_id);
                }
            }
        }
        recent.path_for(key.path_id)
    };
    cx.default_global::<Reveals>().shown.remove(&key);
    if let Some(path) = path_arc {
        let asset_key = AssetKey {
            path,
            edge: u32::from(key.edge),
        };
        if let Some(Some(image)) = cx.fetch_asset::<CoverAsset>(&asset_key) {
            cx.drop_image(image, None);
        }
        cx.remove_asset::<CoverAsset>(&asset_key);
    }
}

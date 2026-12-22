//! Finding album covers and decoding them to drawable pixels.
//!
//! Uses a two-level cache so covers are decoded once and reused across rungs,
//! pages, and launches:
//! - A bounded in-memory LRU of encoded source bytes keyed by `(path, mtime, len)`,
//!   so requesting multiple sizes or accent colors never re-opens the audio file.
//! - A lossless persistent disk thumbnail cache in `$XDG_CACHE_HOME/overture/thumbs`
//!   for thumbnails up to [`DISK_CACHE_MAX_EDGE`] px, storing raw BGRA pixels so
//!   subsequent loads skip JPEG/PNG decoding and resampling entirely.

// Rust guideline compliant 2026-10-09

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::UNIX_EPOCH,
};

use image::{DynamicImage, RgbaImage, imageops};
use lofty::{
    config::{ParseOptions, ParsingMode},
    file::TaggedFileExt,
    picture::PictureType,
    probe::Probe,
};

/// File names checked next to the audio, in order, when it has no embedded art.
const COVER_FILES: &[&str] = &[
    "cover.jpg",
    "cover.png",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "front.png",
    "album.jpg",
    "album.png",
    "Cover.jpg",
    "Folder.jpg",
    "Front.jpg",
];

/// Largest source image decoded, per side, so a stray 20000 px scan cannot stall a worker.
const MAX_SOURCE_EDGE: u32 = 8192;

/// Maximum thumbnail edge stored in the persistent disk cache.
const DISK_CACHE_MAX_EDGE: u32 = 512;

/// Maximum encoded source bytes kept in the in-memory LRU.
const ENCODED_CACHE_BYTES: usize = 24 * 1024 * 1024;

/// Maximum disk space used by the thumbnail cache before oldest files are pruned.
const DISK_CACHE_MAX_BYTES: u64 = 160 * 1024 * 1024;

/// Magic header for lossless BGRA disk thumbnails.
const THUMB_MAGIC: [u8; 4] = *b"OVT1";

/// A decoded cover: BGRA pixels, square, `size` × `size`.
#[derive(Debug, Clone)]
pub struct Cover {
    /// Width and height in pixels.
    pub size: u32,
    /// Pixels in BGRA order, premultiplied-free, row-major.
    pub bgra: Vec<u8>,
}

/// File identity used to validate cached cover data against on-disk edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FileStamp {
    mtime_ns: u64,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Some(FileStamp {
        mtime_ns,
        len: meta.len(),
    })
}

/// Bounded in-memory LRU of encoded cover bytes (plus negative hits).
#[derive(Default)]
struct EncodedCache {
    tick: u64,
    bytes: usize,
    entries: HashMap<PathBuf, EncodedEntry>,
}

struct EncodedEntry {
    stamp: FileStamp,
    data: Option<Arc<[u8]>>,
    used: u64,
}

impl EncodedCache {
    fn get(&mut self, path: &Path, stamp: FileStamp) -> Option<Option<Arc<[u8]>>> {
        let entry = self.entries.get_mut(path)?;
        if entry.stamp != stamp {
            return None;
        }
        self.tick += 1;
        entry.used = self.tick;
        Some(entry.data.clone())
    }

    fn insert(&mut self, path: PathBuf, stamp: FileStamp, data: Option<Arc<[u8]>>) {
        let added = data.as_ref().map_or(0, |b| b.len());
        if added > ENCODED_CACHE_BYTES / 2 {
            return;
        }
        self.tick += 1;
        let used = self.tick;
        if let Some(old) = self.entries.insert(
            path,
            EncodedEntry {
                stamp,
                data,
                used,
            },
        ) {
            self.bytes = self
                .bytes
                .saturating_sub(old.data.as_ref().map_or(0, |b| b.len()));
        }
        self.bytes += added;
        if self.bytes > ENCODED_CACHE_BYTES || self.entries.len() > 2048 {
            let mut order: Vec<(u64, PathBuf)> = self
                .entries
                .iter()
                .map(|(k, v)| (v.used, k.clone()))
                .collect();
            order.sort_unstable_by_key(|(u, _)| *u);
            for (_, key) in order {
                if self.bytes <= ENCODED_CACHE_BYTES * 3 / 4 && self.entries.len() <= 1536 {
                    break;
                }
                if let Some(removed) = self.entries.remove(&key) {
                    self.bytes = self
                        .bytes
                        .saturating_sub(removed.data.as_ref().map_or(0, |b| b.len()));
                }
            }
        }
    }

    fn invalidate(&mut self, paths: &[PathBuf]) {
        for path in paths {
            if let Some(removed) = self.entries.remove(path) {
                self.bytes = self
                    .bytes
                    .saturating_sub(removed.data.as_ref().map_or(0, |b| b.len()));
            }
        }
    }
}

fn encoded_cache() -> &'static Mutex<EncodedCache> {
    static CACHE: OnceLock<Mutex<EncodedCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(EncodedCache::default()))
}

fn thumb_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })?;
        let dir = base.join("overture").join("thumbs");
        fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .as_ref()
}

/// 128-bit FNV-1a hash of `(path, stamp, edge)` for collision-free cache filenames.
fn thumb_filename(path: &Path, stamp: FileStamp, size: u32) -> String {
    fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
        let mut h = seed;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
    let path_bytes = path.as_os_str().as_encoded_bytes();
    let mut h1 = fnv1a(0xcbf2_9ce4_8422_2325, path_bytes);
    h1 = fnv1a(h1, &stamp.mtime_ns.to_le_bytes());
    h1 = fnv1a(h1, &stamp.len.to_le_bytes());
    h1 = fnv1a(h1, &size.to_le_bytes());

    let mut h2 = fnv1a(0x8422_2325_cbf2_9ce4, &size.to_le_bytes());
    h2 = fnv1a(h2, &stamp.len.to_le_bytes());
    h2 = fnv1a(h2, &stamp.mtime_ns.to_le_bytes());
    h2 = fnv1a(h2, path_bytes);

    format!("{h1:016x}{h2:016x}.ovt")
}

fn read_disk_thumb(path: &Path, stamp: FileStamp, size: u32) -> Option<Cover> {
    if size > DISK_CACHE_MAX_EDGE {
        return None;
    }
    let dir = thumb_dir()?;
    let cache_path = dir.join(thumb_filename(path, stamp, size));
    let mut file = File::open(&cache_path).ok()?;
    let mut header = [0u8; 16];
    file.read_exact(&mut header).ok()?;
    if header[0..4] != THUMB_MAGIC {
        return None;
    }
    let actual_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if actual_size == 0 || actual_size > DISK_CACHE_MAX_EDGE {
        return None;
    }
    let byte_len = (actual_size as usize)
        .checked_mul(actual_size as usize)?
        .checked_mul(4)?;
    let mut bgra = vec![0u8; byte_len];
    file.read_exact(&mut bgra).ok()?;
    Some(Cover {
        size: actual_size,
        bgra,
    })
}

fn write_disk_thumb(path: &Path, stamp: FileStamp, requested_size: u32, cover: &Cover) {
    if requested_size > DISK_CACHE_MAX_EDGE || cover.size > DISK_CACHE_MAX_EDGE {
        return;
    }
    let Some(dir) = thumb_dir() else {
        return;
    };
    let name = thumb_filename(path, stamp, requested_size);
    let final_path = dir.join(&name);
    let tmp_path = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&THUMB_MAGIC);
    header[4..8].copy_from_slice(&cover.size.to_le_bytes());
    let ok = File::create(&tmp_path)
        .and_then(|mut file| {
            file.write_all(&header)?;
            file.write_all(&cover.bgra)?;
            Ok(())
        })
        .is_ok();
    if ok {
        let _ = fs::rename(&tmp_path, &final_path);
        maybe_prune_disk_cache(dir);
    } else {
        let _ = fs::remove_file(&tmp_path);
    }
}

fn maybe_prune_disk_cache(dir: &Path) {
    static PRUNED: AtomicBool = AtomicBool::new(false);
    if PRUNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let dir = dir.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("overture-thumb-prune".to_owned())
        .spawn(move || {
            let Ok(entries) = fs::read_dir(&dir) else {
                return;
            };
            let mut files: Vec<(u64, u64, PathBuf)> = Vec::new();
            let mut total = 0u64;
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let len = meta.len();
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                total += len;
                files.push((mtime, len, path));
            }
            if total <= DISK_CACHE_MAX_BYTES {
                return;
            }
            files.sort_unstable_by_key(|(mtime, _, _)| *mtime);
            let target = DISK_CACHE_MAX_BYTES * 3 / 4;
            for (_, len, path) in files {
                if total <= target {
                    break;
                }
                if fs::remove_file(path).is_ok() {
                    total = total.saturating_sub(len);
                }
            }
        });
}

/// Drops cached encoded cover bytes for `paths`, called after rewriting track artwork.
pub fn invalidate_cover_cache(paths: &[PathBuf]) {
    if let Ok(mut cache) = encoded_cache().lock() {
        cache.invalidate(paths);
    }
}

/// Cached lookup of encoded cover bytes for `path`.
fn cover_bytes_cached(path: &Path, stamp: Option<FileStamp>) -> Option<Arc<[u8]>> {
    if let Some(stamp) = stamp
        && let Ok(mut cache) = encoded_cache().lock()
        && let Some(hit) = cache.get(path, stamp)
    {
        return hit;
    }
    let loaded: Option<Arc<[u8]>> = embedded(path)
        .or_else(|| {
            let folder = path.parent()?;
            COVER_FILES
                .iter()
                .find_map(|name| fs::read(folder.join(name)).ok())
        })
        .map(Arc::from);
    if let Some(stamp) = stamp
        && let Ok(mut cache) = encoded_cache().lock()
    {
        cache.insert(path.to_path_buf(), stamp, loaded.clone());
    }
    loaded
}

/// The encoded cover image for the track at `path`: its embedded picture, else a file in its folder.
///
/// Embedded art wins because it belongs to this one file, while a folder image
/// is shared by everything beside it and may be stale or meant for another disc.
#[must_use]
pub fn cover_for(path: &Path) -> Option<Vec<u8>> {
    let stamp = file_stamp(path);
    cover_bytes_cached(path, stamp).map(|bytes| bytes.to_vec())
}

/// The image file beside the track at `path` that is shown when it has no embedded art, if any.
#[must_use]
pub fn folder_cover(path: &Path) -> Option<PathBuf> {
    let folder = path.parent()?;
    COVER_FILES
        .iter()
        .map(|name| folder.join(name))
        .find(|candidate| candidate.is_file())
}

/// Whether the track at `path` has a cover, beside it or embedded.
#[must_use]
pub fn has_cover(path: &Path) -> bool {
    embedded(path).is_some() || folder_cover(path).is_some()
}

/// The front cover embedded in the tags of `path`, skipping audio property parsing.
fn embedded(path: &Path) -> Option<Vec<u8>> {
    let options = ParseOptions::new()
        .read_properties(false)
        .parsing_mode(ParsingMode::Relaxed);
    let file = Probe::open(path).ok()?.options(options).read().ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    let pictures = tag.pictures();
    pictures
        .iter()
        .find(|picture| picture.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first())
        .map(|picture| picture.data().to_vec())
}

/// Decodes the cover of the track at `path`, center-cropped square and scaled to `size`.
#[must_use]
pub fn load_cover(path: &Path, size: u32) -> Option<Cover> {
    let stamp = file_stamp(path);
    if let Some(stamp) = stamp
        && let Some(cached) = read_disk_thumb(path, stamp, size)
    {
        return Some(cached);
    }
    let bytes = cover_bytes_cached(path, stamp)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&*bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_EDGE);
    limits.max_image_height = Some(MAX_SOURCE_EDGE);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let square = square_rgba(&decoded, size);
    drop(decoded);
    let actual_size = square.width();
    let mut bgra = square.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let cover = Cover {
        size: actual_size,
        bgra,
    };
    if let Some(stamp) = stamp {
        write_disk_thumb(path, stamp, size, &cover);
    }
    Some(cover)
}

/// The centered square of `image`, shrunk to at most `size` pixels wide, as RGBA.
///
/// Reads the decoded pixels in place: no cropped copy, no floating-point
/// resampling buffer and no full-size RGBA conversion, each of which held
/// another 25 MB or so for a 3000 px cover. Only the small result is
/// converted. Area averaging weighs every source pixel, so a large cover
/// shrinks without the aliasing a triangle filter shows at large ratios.
fn square_rgba(image: &DynamicImage, size: u32) -> RgbaImage {
    let side = image.width().min(image.height());
    let (x, y) = ((image.width() - side) / 2, (image.height() - side) / 2);
    let edge = size.min(side);
    // `thumbnail` is generic over a pixel bound `image` keeps private, so
    // each pixel type is spelled out rather than named in a generic helper.
    macro_rules! shrunk {
        ($pixels:expr) => {{
            let square = imageops::crop_imm($pixels, x, y, side, side);
            if edge == side {
                square.to_image()
            } else {
                imageops::thumbnail(&*square, edge, edge)
            }
        }};
    }
    match image {
        DynamicImage::ImageRgb8(pixels) => DynamicImage::ImageRgb8(shrunk!(pixels)).into_rgba8(),
        DynamicImage::ImageRgba8(pixels) => shrunk!(pixels),
        DynamicImage::ImageLuma8(pixels) => DynamicImage::ImageLuma8(shrunk!(pixels)).into_rgba8(),
        other => {
            let rgba = other.to_rgba8();
            shrunk!(&rgba)
        }
    }
}

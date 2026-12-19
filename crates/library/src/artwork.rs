//! Finding album covers and decoding them to drawable pixels.

// Rust guideline compliant 2026-10-09

use std::{fs, path::Path};

use image::{DynamicImage, imageops::FilterType};
use lofty::{file::TaggedFileExt, picture::PictureType};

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

/// A decoded cover: BGRA pixels, square, `size` × `size`.
#[derive(Debug, Clone)]
pub struct Cover {
    /// Width and height in pixels.
    pub size: u32,
    /// Pixels in BGRA order, premultiplied-free, row-major.
    pub bgra: Vec<u8>,
}

/// The encoded cover image for the track at `path`: its embedded picture, else a file in its folder.
///
/// Embedded art wins because it belongs to this one file, while a folder image
/// is shared by everything beside it and may be stale or meant for another disc.
#[must_use]
pub fn cover_for(path: &Path) -> Option<Vec<u8>> {
    embedded(path).or_else(|| {
        let folder = path.parent()?;
        COVER_FILES
            .iter()
            .find_map(|name| fs::read(folder.join(name)).ok())
    })
}

/// The image file beside the track at `path` that is shown when it has no embedded art, if any.
#[must_use]
pub fn folder_cover(path: &Path) -> Option<std::path::PathBuf> {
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

/// The front cover embedded in the tags of `path`.
fn embedded(path: &Path) -> Option<Vec<u8>> {
    let file = lofty::read_from_path(path).ok()?;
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
    let bytes = cover_for(path)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_EDGE);
    limits.max_image_height = Some(MAX_SOURCE_EDGE);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let side = decoded.width().min(decoded.height());
    let square = decoded.crop_imm(
        (decoded.width() - side) / 2,
        (decoded.height() - side) / 2,
        side,
        side,
    );
    let scaled = if side > size {
        // Triangle is visibly as sharp as Lanczos at cover sizes and several times faster.
        square.resize_exact(size, size, FilterType::Triangle)
    } else {
        square
    };
    let size = scaled.width();
    let mut bgra = DynamicImage::ImageRgba8(scaled.into_rgba8()).into_bytes();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Cover { size, bgra })
}

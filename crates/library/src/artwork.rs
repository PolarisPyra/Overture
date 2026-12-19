//! Finding album covers and decoding them to drawable pixels.

// Rust guideline compliant 2026-10-09

use std::{fs, path::Path};

use image::{DynamicImage, RgbaImage, imageops};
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
    let square = square_rgba(&decoded, size);
    drop(decoded);
    let size = square.width();
    let mut bgra = square.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Cover { size, bgra })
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

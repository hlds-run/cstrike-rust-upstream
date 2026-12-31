//! Decoded RGBA8 images.

use std::io::Cursor;

use ::image::{ImageFormat, ImageReader, Limits};
use gs_fs::FileSystem;

use crate::AssetError;

/// The longest side of an image taken, and the most bytes it comes to: a packed file of a few
/// kilobytes may claim to be any size.
const MAX_SIDE: u32 = 8192;
const MAX_BYTES: u64 = 4096 * 4096 * 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA8, top row first.
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// Loads a TGA/BMP/PNG through the game filesystem.
    pub fn load(fs: &FileSystem, path: &str) -> Result<Self, AssetError> {
        Self::named(path, &fs.read(path)?)
    }

    /// The bytes of image file `path` decoded.
    pub fn named(path: &str, bytes: &[u8]) -> Result<Self, AssetError> {
        let decode_err = |e: ::image::ImageError| AssetError::Decode { path: path.to_owned(), detail: e.to_string() };
        // TGA has no magic number, so the format must come from the extension.
        let format = ImageFormat::from_path(path).map_err(decode_err)?;
        Self::decode(bytes, format).map_err(decode_err)
    }

    /// An image file's bytes decoded.
    pub fn decode(bytes: &[u8], format: ImageFormat) -> Result<Self, ::image::ImageError> {
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_BYTES);
        reader.limits(limits);
        let decoded = reader.decode()?.into_rgba8();
        Ok(Self { width: decoded.width(), height: decoded.height(), pixels: decoded.into_raw() })
    }
}

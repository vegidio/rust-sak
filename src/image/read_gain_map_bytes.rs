use super::dispatch::{DecodeFormat, read_gain_map_any};
use super::error::{ImageError, Result};
use super::gain_map::GainMap;

/// Reads the HDR gain map from the encoded image in `bytes`, guessing the format from the magic bytes. `None` if it has
/// none, which includes every image in a format that [cannot](super::ImageFormat::supports_gain_map).
///
/// See [`read_gain_map_file`](super::read_gain_map_file) for what comes back.
///
/// # Errors
///
/// Returns [`ImageError::UnrecognizedFormat`] if the bytes match no known format, [`ImageError::InvalidGainMap`] if the
/// gain map does not say how to apply it, and the codec's own error if it cannot be decoded.
///
/// ```
/// use image::{DynamicImage, RgbImage};
/// use rust_sak::image::{ImageFormat, encode_writer, read_gain_map_bytes};
///
/// let mut bytes = Vec::new();
/// let image = DynamicImage::ImageRgb8(RgbImage::new(2, 2));
/// encode_writer(&image, &mut bytes, ImageFormat::Jpeg, None)?;
///
/// assert_eq!(read_gain_map_bytes(&bytes)?, None);
/// # Ok::<(), rust_sak::image::ImageError>(())
/// ```
pub fn read_gain_map_bytes(bytes: &[u8]) -> Result<Option<GainMap>> {
    let format = DecodeFormat::from_magic(bytes).ok_or(ImageError::UnrecognizedFormat)?;
    read_gain_map_any(bytes, format)
}

use std::path::Path;

use super::dispatch::{DecodeFormat, read_gain_map_any};
use super::error::{ImageError, Result};
use super::gain_map::GainMap;

/// Reads the HDR gain map from the image file at `path`, selecting the format from the file extension. `None` if it has
/// none, which includes every image in a format that [cannot](super::ImageFormat::supports_gain_map).
///
/// It comes back upright, like the picture [`decode_file`](super::decode_file) returns, so the two can be written out
/// together. Only gain maps of the ISO 21496-1 and Ultra HDR kinds are read, not the private one of older iPhones.
///
/// # Errors
///
/// Returns [`ImageError::UnknownExtension`] if the path has no recognized image extension,
/// [`ImageError::Io`](super::ImageError::Io) if the file cannot be read, [`ImageError::InvalidGainMap`] if the gain map
/// does not say how to apply it, and the codec's own error if it cannot be decoded.
///
/// ```no_run
/// use rust_sak::image::{
///     decode_file, encode_file_with_gain_map, encode_file_with_metadata, read_gain_map_file, read_metadata_file,
/// };
///
/// // Convert a photo without losing what makes it brighter on an HDR display.
/// let image = decode_file("photo.jpg")?;
/// let metadata = read_metadata_file("photo.jpg")?;
/// match read_gain_map_file("photo.jpg")? {
///     Some(gain_map) => encode_file_with_gain_map(&image, "photo.avif", None, &metadata, &gain_map)?,
///     None => encode_file_with_metadata(&image, "photo.avif", None, &metadata)?,
/// }
/// # Ok::<(), rust_sak::image::ImageError>(())
/// ```
pub fn read_gain_map_file(path: impl AsRef<Path>) -> Result<Option<GainMap>> {
    let path = path.as_ref();
    let format = DecodeFormat::from_path(path).ok_or(ImageError::UnknownExtension)?;
    read_gain_map_any(&std::fs::read(path)?, format)
}

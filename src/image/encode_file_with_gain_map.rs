use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use ::image::DynamicImage;

use super::dispatch::encode_with_gain_map;
use super::error::{ImageError, Result};
use super::gain_map::GainMap;
use super::metadata::Metadata;
use super::{EncodeOptions, ImageFormat};

/// [`encode_file_with_metadata`](super::encode_file_with_metadata), with an HDR gain map beside the image: an Ultra HDR
/// JPEG, or an AVIF or HEIF with a gain map. Viewers that do not know about gain maps show the image itself.
///
/// The gain map has to be framed like the image, but not to be of the same size. It is written with the quality of the
/// image, or 90 if that is lower.
///
/// Everything is checked before the file is created, so when something is refused an existing file is left as it was.
/// An EXIF orientation other than normal goes for both. AVIF and HEIF viewers disagree on how to record that, so for
/// those the pixels are turned, and the orientation reset.
///
/// # Errors
///
/// Returns [`ImageError::UnsupportedGainMap`] if the format is not JPEG, AVIF or HEIF (see
/// [`ImageFormat::supports_gain_map`]), [`ImageError::InvalidGainMap`] if the gain map does not say how to apply it, and
/// otherwise the same errors as [`encode_file_with_metadata`](super::encode_file_with_metadata).
///
/// See [`read_gain_map_file`](super::read_gain_map_file) for an example.
pub fn encode_file_with_gain_map(
    image: &DynamicImage,
    path: impl AsRef<Path>,
    options: Option<EncodeOptions>,
    metadata: &Metadata,
    gain_map: &GainMap,
) -> Result<()> {
    let path = path.as_ref();
    let format = ImageFormat::from_path(path).ok_or(ImageError::UnknownExtension)?;
    let mut writer = encode_with_gain_map(image, format, options, metadata, gain_map, || {
        Ok(BufWriter::new(File::create(path)?))
    })?;

    // `BufWriter` swallows a write failure on drop, which would turn a full disk into a silently truncated image.
    writer.flush()?;

    Ok(())
}

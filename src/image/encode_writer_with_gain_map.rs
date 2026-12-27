use std::io::Write;

use ::image::DynamicImage;

use super::dispatch::encode_with_gain_map;
use super::error::Result;
use super::gain_map::GainMap;
use super::metadata::Metadata;
use super::{EncodeOptions, ImageFormat};

/// [`encode_writer_with_metadata`](super::encode_writer_with_metadata), with an HDR gain map beside the image.
///
/// See [`encode_file_with_gain_map`](super::encode_file_with_gain_map) for how it is written. Everything is checked
/// first, so when something is refused nothing has been written.
///
/// # Errors
///
/// Returns [`ImageError::UnsupportedGainMap`](super::ImageError::UnsupportedGainMap) if `format` is not JPEG, AVIF or
/// HEIF, [`ImageError::InvalidGainMap`](super::ImageError::InvalidGainMap) if the gain map does not say how to apply it,
/// and otherwise the same errors as [`encode_writer_with_metadata`](super::encode_writer_with_metadata).
pub fn encode_writer_with_gain_map(
    image: &DynamicImage,
    writer: &mut impl Write,
    format: ImageFormat,
    options: Option<EncodeOptions>,
    metadata: &Metadata,
    gain_map: &GainMap,
) -> Result<()> {
    encode_with_gain_map(image, format, options, metadata, gain_map, || Ok(writer))?;
    Ok(())
}

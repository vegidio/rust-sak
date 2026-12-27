use std::io::Write;

use ::image::DynamicImage;

use super::dispatch::{encode_into, resolve_options};
use super::error::Result;
use super::metadata::Metadata;
use super::{EncodeOptions, ImageFormat};

/// [`encode_writer`](super::encode_writer), with EXIF, ICC, XMP and IPTC metadata written into the image.
///
/// See [`encode_file_with_metadata`](super::encode_file_with_metadata) for what is expected of the metadata. It is
/// checked first, so when it is refused nothing has been written.
///
/// # Errors
///
/// Returns [`ImageError::UnsupportedMetadata`](super::ImageError::UnsupportedMetadata) if `format` cannot store one of
/// the kinds given, [`ImageError::InvalidMetadata`](super::ImageError::InvalidMetadata) if a block is malformed, too
/// large for the format, or a profile for a different kind of pixels, and otherwise the same errors as
/// [`encode_writer`](super::encode_writer).
///
/// ```
/// use image::{DynamicImage, RgbImage};
/// use rust_sak::image::{ImageFormat, Metadata, encode_writer_with_metadata, read_metadata_bytes};
///
/// let image = DynamicImage::ImageRgb8(RgbImage::new(2, 2));
/// let metadata = Metadata::default().with_xmp("<x:xmpmeta xmlns:x='adobe:ns:meta/'/>");
///
/// let mut bytes = Vec::new();
/// encode_writer_with_metadata(&image, &mut bytes, ImageFormat::Png, None, &metadata)?;
///
/// assert_eq!(read_metadata_bytes(&bytes)?, metadata);
/// # Ok::<(), rust_sak::image::ImageError>(())
/// ```
pub fn encode_writer_with_metadata(
    image: &DynamicImage,
    writer: &mut impl Write,
    format: ImageFormat,
    options: Option<EncodeOptions>,
    metadata: &Metadata,
) -> Result<()> {
    let options = resolve_options(format, options)?;
    let metadata = metadata.check(image, format)?;
    encode_into(image, options, metadata, writer)
}

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use ::image::DynamicImage;

use super::dispatch::{encode_into, resolve_options};
use super::error::{ImageError, Result};
use super::metadata::Metadata;
use super::{EncodeOptions, ImageFormat};

/// [`encode_file`](super::encode_file), with EXIF, ICC, XMP and IPTC metadata written into the file.
///
/// The metadata is checked before the file is created, so when it is refused an existing file is left as it was.
///
/// The pixels are written as they are. An ICC profile has to be the one they are already in, and an EXIF orientation
/// other than normal makes viewers turn the picture; [`read_metadata_file`](super::read_metadata_file) returns
/// metadata that is right on both counts for the image [`decode_file`](super::decode_file) returns.
///
/// # Errors
///
/// Returns [`ImageError::UnsupportedMetadata`] if the format cannot store one of the kinds given (see
/// [`Metadata::retain_supported`]), [`ImageError::InvalidMetadata`] if a block is malformed, too large for the format,
/// or a profile for a different kind of pixels, and otherwise the same errors as
/// [`encode_file`](super::encode_file).
///
/// ```no_run
/// use rust_sak::image::{ImageFormat, decode_file, encode_file_with_metadata, read_metadata_file};
///
/// let image = decode_file("photo.jpg")?;
/// // GIF cannot hold EXIF, so say that losing it is fine.
/// let metadata = read_metadata_file("photo.jpg")?.retain_supported(ImageFormat::Gif);
/// encode_file_with_metadata(&image, "photo.gif", None, &metadata)?;
/// # Ok::<(), rust_sak::image::ImageError>(())
/// ```
pub fn encode_file_with_metadata(
    image: &DynamicImage,
    path: impl AsRef<Path>,
    options: Option<EncodeOptions>,
    metadata: &Metadata,
) -> Result<()> {
    let path = path.as_ref();
    let format = ImageFormat::from_path(path).ok_or(ImageError::UnknownExtension)?;
    let options = resolve_options(format, options)?;
    let metadata = metadata.check(image, format)?;

    let mut writer = BufWriter::new(File::create(path)?);
    encode_into(image, options, metadata, &mut writer)?;

    // `BufWriter` swallows a write failure on drop, which would turn a full disk into a silently truncated image.
    writer.flush()?;

    Ok(())
}

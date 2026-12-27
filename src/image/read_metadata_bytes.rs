use std::io::Cursor;

use super::dispatch::{DecodeFormat, read_metadata_any};
use super::error::{ImageError, Result};
use super::metadata::Metadata;

/// Reads the EXIF, ICC and XMP metadata of the encoded image in `bytes` **without decoding the pixels**, guessing the
/// format from its magic bytes.
///
/// What comes back describes the picture that [`decode_bytes`](super::decode_bytes) returns, so the two can be encoded
/// together. That means two differences from what the file stores:
///
/// - **The EXIF orientation is reset to normal**, because decoding has already turned the picture upright. An
///   orientation repeated inside the XMP is left alone.
/// - **An ICC profile for other pixels is left out**: a CMYK image decodes to RGB, which its profile does not describe.
///   [`ImageInfo::color_profile`](super::ImageInfo::color_profile) still names it.
///
/// A kind the image does not have is `None`, and an image without any is not an error.
///
/// # Errors
///
/// Returns [`ImageError::UnrecognizedFormat`] if no supported format's signature matches, and the codec's own error
/// if the header is malformed. With the `image-raw` feature on, a RAW container that is not TIFF-based gives
/// `ImageError::RawMetadataUnsupported`.
///
/// ```no_run
/// use rust_sak::image::read_metadata_bytes;
///
/// let bytes = std::fs::read("photo.jpg")?;
/// if let Some(xmp) = read_metadata_bytes(&bytes)?.xmp {
///     println!("{}", String::from_utf8_lossy(&xmp));
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_metadata_bytes(bytes: &[u8]) -> Result<Metadata> {
    let format = DecodeFormat::from_magic(bytes).ok_or(ImageError::UnrecognizedFormat)?;
    read_metadata_any(Cursor::new(bytes), format)
}

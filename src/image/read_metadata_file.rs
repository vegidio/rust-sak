use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use super::dispatch::{DecodeFormat, read_metadata_any};
use super::error::{ImageError, Result};
use super::metadata::Metadata;

/// Reads the EXIF, ICC and XMP metadata of the image at `path` **without decoding the pixels**, selecting the codec
/// from the file extension.
///
/// See [`read_metadata_bytes`](super::read_metadata_bytes) for how the result relates to what the file stores: it
/// describes the upright picture that [`decode_file`](super::decode_file) returns.
///
/// With the `image-raw` feature on this also reads EXIF and XMP from the TIFF-based camera RAW formats (NEF, CR2, ARW,
/// DNG, PEF and others). They never give an ICC profile, because RAW is always developed to sRGB.
///
/// # Errors
///
/// Returns [`ImageError::UnknownExtension`] if the path has no recognized image extension,
/// [`ImageError::Io`](super::ImageError::Io) if the file cannot be read, and the codec's own error if the header is
/// malformed. With `image-raw`, a RAW container that is not TIFF-based (CR3, RAF, ORF, RW2) gives
/// `ImageError::RawMetadataUnsupported`.
///
/// ```no_run
/// use rust_sak::image::{decode_file, encode_file_with_metadata, read_metadata_file};
///
/// // Convert a photo without losing its capture date, GPS position or color profile.
/// let image = decode_file("photo.heic")?;
/// let metadata = read_metadata_file("photo.heic")?;
/// encode_file_with_metadata(&image, "photo.jpg", None, &metadata)?;
/// # Ok::<(), rust_sak::image::ImageError>(())
/// ```
pub fn read_metadata_file(path: impl AsRef<Path>) -> Result<Metadata> {
    let path = path.as_ref();
    let format = DecodeFormat::from_path(path).ok_or(ImageError::UnknownExtension)?;
    read_metadata_any(BufReader::new(File::open(path)?), format)
}

use std::fmt;

use ::image::metadata::Orientation;
use ::image::{DynamicImage, ImageDecoder, ImageResult};

use super::ImageFormat;
use super::dispatch::writes_grayscale;
use super::error::{ImageError, Result};
use super::{exif, jpeg, tiff_ifd, xmp};

/// The marker JPEG puts in front of an EXIF block. Some tools copy it into other formats too.
const EXIF_PREFIX: &[u8] = b"Exif\0\0";

/// The largest EXIF block a JPEG holds: one segment, less its length field and the `Exif\0\0` marker.
const JPEG_MAX_EXIF: usize = 65_535 - 2 - EXIF_PREFIX.len();

/// The largest ICC profile a JPEG holds: 255 numbered segments.
const JPEG_MAX_ICC: usize = 255 * (65_535 - 2 - 14);

/// One of the four kinds of metadata an image file can carry beside its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetadataKind {
    /// Camera and capture details: make, model, dates, exposure, GPS position.
    Exif,
    /// The color profile the pixels are expressed in.
    Icc,
    /// Adobe's XML metadata: titles, ratings, keywords, edit history.
    Xmp,
    /// The older form of titles, keywords and credits, which news and stock photo software still goes by.
    Iptc,
}

impl MetadataKind {
    /// Every kind, in declaration order.
    pub const ALL: [MetadataKind; 4] = [
        MetadataKind::Exif,
        MetadataKind::Icc,
        MetadataKind::Xmp,
        MetadataKind::Iptc,
    ];
}

impl fmt::Display for MetadataKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            MetadataKind::Exif => "EXIF",
            MetadataKind::Icc => "ICC",
            MetadataKind::Xmp => "XMP",
            MetadataKind::Iptc => "IPTC",
        })
    }
}

impl ImageFormat {
    /// Whether a file of this format can store metadata of the given `kind`.
    ///
    /// JPEG and TIFF store all four. PNG, AVIF, HEIF and WebP have no IPTC, GIF has neither that nor EXIF, and BMP has
    /// only the ICC profile.
    pub fn supports_metadata(self, kind: MetadataKind) -> bool {
        match self {
            ImageFormat::Bmp => kind == MetadataKind::Icc,
            ImageFormat::Gif => matches!(kind, MetadataKind::Icc | MetadataKind::Xmp),
            ImageFormat::Png | ImageFormat::Avif | ImageFormat::Heif | ImageFormat::WebP => kind != MetadataKind::Iptc,
            ImageFormat::Jpeg | ImageFormat::Tiff => true,
        }
    }
}

/// The metadata stored beside an image's pixels, each kind as the raw bytes of its own standard.
///
/// Read it with [`read_metadata_file`](super::read_metadata_file) or
/// [`read_metadata_bytes`](super::read_metadata_bytes), and write it with
/// [`encode_file_with_metadata`](super::encode_file_with_metadata) or
/// [`encode_writer_with_metadata`](super::encode_writer_with_metadata). An empty block is the same as `None`.
///
/// This module does not interpret the blocks; a crate such as [`kamadak-exif`](https://docs.rs/kamadak-exif) parses
/// the EXIF one.
///
/// ```
/// use rust_sak::image::{ImageFormat, Metadata, MetadataKind};
///
/// let metadata = Metadata::default().with_exif(*b"II*\0\x08\0\0\0\0\0\0\0\0\0").with_xmp("<x:xmpmeta/>");
///
/// // GIF has no EXIF, so it has to be given up before writing one.
/// assert!(!ImageFormat::Gif.supports_metadata(MetadataKind::Exif));
/// let metadata = metadata.retain_supported(ImageFormat::Gif);
/// assert_eq!(metadata.exif, None);
/// assert!(metadata.xmp.is_some());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// The EXIF block, starting at its TIFF header (`II*\0` or `MM\0*`). A leading `Exif\0\0`, as JPEG stores, is
    /// accepted when writing and never present after reading.
    pub exif: Option<Vec<u8>>,
    /// The ICC color profile. Attaching one never converts the pixels: it has to be the profile they are already in.
    pub icc: Option<Vec<u8>>,
    /// The XMP packet, as XML text.
    pub xmp: Option<Vec<u8>>,
    /// The IPTC data: a series of IIM records, each starting with the byte `0x1C`. The Photoshop resources a JPEG wraps
    /// it in are not included.
    pub iptc: Option<Vec<u8>>,
}

impl Metadata {
    /// Whether there is no metadata of any kind.
    pub fn is_empty(&self) -> bool {
        MetadataKind::ALL.into_iter().all(|kind| self.get(kind).is_none())
    }

    /// Sets the EXIF block.
    pub fn with_exif(mut self, exif: impl Into<Vec<u8>>) -> Self {
        self.exif = Some(exif.into());
        self
    }

    /// Sets the ICC color profile.
    pub fn with_icc(mut self, icc: impl Into<Vec<u8>>) -> Self {
        self.icc = Some(icc.into());
        self
    }

    /// Sets the XMP packet.
    pub fn with_xmp(mut self, xmp: impl Into<Vec<u8>>) -> Self {
        self.xmp = Some(xmp.into());
        self
    }

    /// Sets the IPTC data.
    pub fn with_iptc(mut self, iptc: impl Into<Vec<u8>>) -> Self {
        self.iptc = Some(iptc.into());
        self
    }

    /// Drops the kinds `format` [cannot store](ImageFormat::supports_metadata), so that encoding to it does not fail
    /// with [`ImageError::UnsupportedMetadata`].
    pub fn retain_supported(self, format: ImageFormat) -> Self {
        let keep = |kind, block: Option<Vec<u8>>| block.filter(|_| format.supports_metadata(kind));
        Self {
            exif: keep(MetadataKind::Exif, self.exif),
            icc: keep(MetadataKind::Icc, self.icc),
            xmp: keep(MetadataKind::Xmp, self.xmp),
            iptc: keep(MetadataKind::Iptc, self.iptc),
        }
    }

    /// The block of the given kind, with an empty one taken as absent.
    fn get(&self, kind: MetadataKind) -> Option<&[u8]> {
        let block = match kind {
            MetadataKind::Exif => &self.exif,
            MetadataKind::Icc => &self.icc,
            MetadataKind::Xmp => &self.xmp,
            MetadataKind::Iptc => &self.iptc,
        };
        block.as_deref().filter(|block| !block.is_empty())
    }

    /// Turns blocks as a file stores them into ones that describe the pixels a decode returns: the EXIF is updated for
    /// the orientation the decode has applied, what the XMP says of other images in the file is removed, and a profile
    /// for other pixels than those (a CMYK one, whose picture comes back as RGB) is dropped. A block that is not what it
    /// claims to be is dropped as well.
    pub(super) fn from_stored(stored: StoredMetadata, grayscale: bool) -> Self {
        let StoredMetadata {
            exif,
            icc,
            xmp,
            iptc,
            turn,
            size,
        } = stored;
        let exif = exif.and_then(|exif| {
            let mut exif = strip_exif_prefix(&exif).to_vec();
            let orientation = turn.unwrap_or_else(|| exif::orientation(&exif));
            exif::turn_upright(&mut exif, orientation, size);
            has_tiff_header(&exif).then_some(exif)
        });
        let icc = icc.filter(|icc| match color_space(icc) {
            Some(b"RGB ") => true,
            Some(b"GRAY") => grayscale,
            _ => false,
        });

        Self {
            exif,
            icc,
            xmp: xmp.map(xmp::without_container).filter(|xmp| !xmp.is_empty()),
            iptc: iptc.filter(|iptc| is_iptc(iptc)),
        }
    }

    /// Checks that all of this can be written beside `image` in a `format` file. Called before anything is written, so
    /// a refusal leaves the destination untouched.
    pub(super) fn check(&self, image: &DynamicImage, format: ImageFormat) -> Result<CheckedMetadata<'_>> {
        for kind in MetadataKind::ALL {
            if self.get(kind).is_some() && !format.supports_metadata(kind) {
                return Err(ImageError::UnsupportedMetadata { format, kind });
            }
        }

        let checked = CheckedMetadata {
            exif: self.get(MetadataKind::Exif).map(strip_exif_prefix),
            icc: self.get(MetadataKind::Icc),
            xmp: self.get(MetadataKind::Xmp),
            iptc: self.get(MetadataKind::Iptc),
        };
        if let Some(exif) = checked.exif {
            check_exif(exif, format)?;
        }
        if let Some(icc) = checked.icc {
            check_icc(icc, image, format)?;
        }
        if let Some(xmp) = checked.xmp {
            check_xmp(xmp, format)?;
        }
        if let Some(iptc) = checked.iptc {
            check_iptc(iptc, format)?;
        }
        Ok(checked)
    }
}

/// Metadata as a file stores it, before [`Metadata::from_stored`] makes it fit the decoded pixels.
#[derive(Debug, Default)]
pub(super) struct StoredMetadata {
    /// The EXIF block. For a TIFF it is built from the descriptive tags, and `None` when there are none.
    pub(super) exif: Option<Vec<u8>>,
    /// The ICC profile.
    pub(super) icc: Option<Vec<u8>>,
    /// The XMP packet.
    pub(super) xmp: Option<Vec<u8>>,
    /// The IPTC records.
    pub(super) iptc: Option<Vec<u8>>,
    /// The turn a decode applies, where that is not what the EXIF says.
    pub(super) turn: Option<Orientation>,
    /// The size of the picture before it is turned, where it is known.
    pub(super) size: Option<(u32, u32)>,
}

impl StoredMetadata {
    /// Asks `decoder` for each kind.
    pub(super) fn from_decoder(decoder: &mut impl ImageDecoder) -> ImageResult<Self> {
        Ok(Self {
            exif: decoder.exif_metadata()?,
            icc: decoder.icc_profile()?,
            xmp: decoder.xmp_metadata()?,
            size: Some(decoder.dimensions()),
            ..Self::default()
        })
    }
}

/// [`Metadata`] known to be writable: the EXIF starts at its TIFF header, and no block is empty.
#[derive(Debug, Clone, Copy)]
pub(super) struct CheckedMetadata<'a> {
    pub(super) exif: Option<&'a [u8]>,
    pub(super) icc: Option<&'a [u8]>,
    pub(super) xmp: Option<&'a [u8]>,
    pub(super) iptc: Option<&'a [u8]>,
}

fn check_exif(exif: &[u8], format: ImageFormat) -> Result<()> {
    if !has_tiff_header(exif) {
        return Err(invalid(MetadataKind::Exif, "it does not start with a TIFF header"));
    }
    match format {
        ImageFormat::Jpeg => check_size(MetadataKind::Exif, exif, JPEG_MAX_EXIF),
        // TIFF has no EXIF block to copy the bytes into: the tags are merged into the file's own, so they must parse.
        ImageFormat::Tiff if !tiff_ifd::is_readable_exif(exif) => {
            Err(invalid(MetadataKind::Exif, "its tag directory is unreadable"))
        }
        _ => Ok(()),
    }
}

fn check_icc(icc: &[u8], image: &DynamicImage, format: ImageFormat) -> Result<()> {
    let space = color_space(icc).ok_or_else(|| invalid(MetadataKind::Icc, "its header is malformed"))?;

    let grayscale = writes_grayscale(image.color(), format);
    let fits = match space {
        // PNG alone forbids an RGB profile on a grayscale picture.
        b"RGB " => !(grayscale && format == ImageFormat::Png),
        b"GRAY" => grayscale,
        _ => false,
    };
    if !fits {
        return Err(invalid(
            MetadataKind::Icc,
            format!(
                "it is a `{}` profile, but the pixels are written as {}",
                String::from_utf8_lossy(space).trim_end(),
                if grayscale { "grayscale" } else { "RGB" }
            ),
        ));
    }

    match format {
        ImageFormat::Jpeg => check_size(MetadataKind::Icc, icc, JPEG_MAX_ICC),
        _ => Ok(()),
    }
}

fn check_xmp(xmp: &[u8], format: ImageFormat) -> Result<()> {
    match format {
        // A longer one is split in two, where its structure allows that.
        ImageFormat::Jpeg if jpeg::xmp_segments(xmp).is_none() => check_size(MetadataKind::Xmp, xmp, jpeg::MAX_XMP),
        // Both store it as text: PNG in a UTF-8 chunk, GIF in a block that a NUL would end early.
        ImageFormat::Png | ImageFormat::Gif if xmp.contains(&0) || std::str::from_utf8(xmp).is_err() => {
            Err(invalid(MetadataKind::Xmp, "it is not UTF-8 text"))
        }
        _ => Ok(()),
    }
}

fn check_iptc(iptc: &[u8], format: ImageFormat) -> Result<()> {
    if !is_iptc(iptc) {
        return Err(invalid(MetadataKind::Iptc, "it does not start with a record"));
    }
    match format {
        ImageFormat::Jpeg => check_size(MetadataKind::Iptc, iptc, jpeg::MAX_IPTC),
        _ => Ok(()),
    }
}

fn is_iptc(iptc: &[u8]) -> bool {
    iptc.first() == Some(&0x1C)
}

/// The `image` crate writes a JPEG segment's length without checking that it fits, so an oversized block would give a
/// corrupt file rather than an error.
fn check_size(kind: MetadataKind, block: &[u8], max: usize) -> Result<()> {
    if block.len() <= max {
        return Ok(());
    }
    Err(invalid(
        kind,
        format!("it is {} bytes, and a JPEG holds at most {max}", block.len()),
    ))
}

fn invalid(kind: MetadataKind, reason: impl Into<String>) -> ImageError {
    ImageError::InvalidMetadata {
        kind,
        reason: reason.into(),
    }
}

pub(super) fn strip_exif_prefix(exif: &[u8]) -> &[u8] {
    exif.strip_prefix(EXIF_PREFIX).unwrap_or(exif)
}

fn has_tiff_header(exif: &[u8]) -> bool {
    exif.starts_with(b"II*\0") || exif.starts_with(b"MM\0*")
}

/// The color space an ICC profile describes, or `None` if it has no valid header.
fn color_space(icc: &[u8]) -> Option<&[u8; 4]> {
    let header = icc.first_chunk::<128>()?;
    if &header[36..40] != b"acsp" {
        return None;
    }
    header[16..20].try_into().ok()
}

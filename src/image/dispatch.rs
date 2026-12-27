use std::io::{BufRead, Cursor, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use ::image::codecs::jpeg::JpegEncoder;
use ::image::codecs::png::PngEncoder;
use ::image::metadata::Orientation;
use ::image::{ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageReader, ImageResult};

use super::container;
use super::embed::{self, InsertAt};
use super::error::{ImageError, Result};
use super::gain_map::{Cicp, GainMap, Hdr, Parameters};
use super::icc;
use super::info::ImageInfo;
use super::metadata::{CheckedMetadata, Metadata, MetadataKind, StoredMetadata, strip_exif_prefix};
use super::{EncodeOptions, ImageFormat};
use super::{exif, jpeg, tiff_ifd, xmp};

/// What a decode should be routed to: one of the formats [`ImageFormat`] names, or camera RAW.
///
/// This is what lets [`decode_file`](super::decode_file) and [`decode_bytes`](super::decode_bytes) open everything
/// the build can open, instead of RAW being a parallel set of entry points a caller has to know to reach for. It is
/// deliberately **not** a variant added to [`ImageFormat`], which is the encode target as well as the decode source
/// — see the note on [`RawFormat`](super::RawFormat) for why no RAW format belongs there.
#[derive(Debug, Clone, Copy)]
pub(super) enum DecodeFormat {
    /// One of the eight formats with an encoder to match.
    Image(ImageFormat),
    /// Camera RAW. Carries no format: [`raw_dispatch::decode_raw`](super::raw::dispatch::decode_raw) works from the
    /// bytes alone, and which RAW format it is only matters for reporting.
    #[cfg(feature = "image-raw")]
    Raw,
}

impl DecodeFormat {
    /// Resolves the format from a path's extension.
    ///
    /// A native extension wins: `.tiff` is an ordinary TIFF even though nearly every RAW format is a TIFF
    /// container underneath, which is the same call [`RawFormat::from_extension`](super::RawFormat::from_extension)
    /// makes from the other side.
    pub(super) fn from_path(path: &Path) -> Option<Self> {
        if let Some(format) = ImageFormat::from_path(path) {
            return Some(DecodeFormat::Image(format));
        }

        #[cfg(feature = "image-raw")]
        if super::RawFormat::from_path(path).is_some() {
            return Some(DecodeFormat::Raw);
        }

        None
    }

    /// Resolves the format from leading magic bytes.
    ///
    /// **This finds far less RAW than [`from_path`](DecodeFormat::from_path) does, and cannot do better.** The
    /// TIFF-based RAW formats — NEF, ARW, CR2, PEF, DNG — open with the same four bytes as an ordinary TIFF, so
    /// they are claimed as TIFF here and there is no byte to tell them apart; a file name is the only thing that
    /// does. What this does pick up is the containers carrying a signature of their own (CR3, RAF, RW2, ORF),
    /// which no native format matches and which therefore used to be refused outright.
    pub(super) fn from_magic(bytes: &[u8]) -> Option<Self> {
        if let Some(format) = ImageFormat::from_magic(bytes) {
            return Some(DecodeFormat::Image(format));
        }

        #[cfg(feature = "image-raw")]
        if super::RawFormat::from_magic(bytes).is_some() {
            return Some(DecodeFormat::Raw);
        }

        None
    }
}

/// Decodes `bytes` through whichever codec `format` names. The one decode path.
pub(super) fn decode_any(bytes: &[u8], format: DecodeFormat) -> Result<DynamicImage> {
    match format {
        DecodeFormat::Image(format) => decode_with_format(bytes, format),
        #[cfg(feature = "image-raw")]
        DecodeFormat::Raw => super::raw::dispatch::decode_raw(bytes),
    }
}

/// Decodes `bytes` known to be in `format`, routing native formats through the `image` crate and `avif`/`heif`/`webp`
/// through their dedicated codecs. Shared by every decode entry point.
///
/// Every image comes back **upright**: the orientation a camera or phone records is applied, so a portrait photo is not
/// returned on its side. That matches the RAW path, which has always applied it.
pub(super) fn decode_with_format(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage> {
    let reader = Cursor::new(bytes);
    match format {
        ImageFormat::Avif => Ok(::avif::AvifDecoder::new(reader)
            .and_then(decode_upright)
            .map_err(::avif::AvifError::from)?),
        ImageFormat::Heif => Ok(::heif::HeifDecoder::new(reader)
            .and_then(decode_upright)
            .map_err(::heif::HeifError::from)?),
        ImageFormat::WebP => {
            let mut image = ::webp::decode(bytes)?;
            image.apply_orientation(container::webp_orientation(&mut Cursor::new(bytes)));
            Ok(image)
        }
        // Through a decoder rather than `load_from_memory_with_format`, which is the only way to reach the
        // orientation. `into_decoder` applies the same default allocation limits the one-call form did.
        native => Ok(decode_upright(native_decoder(reader, native)?)?),
    }
}

/// Decodes the pixels and turns them the way the file says to display them. HEIF's decoder has done that already and
/// reports no orientation. One that fails to read is taken as none, as in the probes.
fn decode_upright(mut decoder: impl ImageDecoder) -> ImageResult<DynamicImage> {
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// The `image` crate's decoder for a native format, with only the header read.
///
/// # Panics
///
/// If `format` is one of the formats with a dedicated codec (`avif`/`heif`/`webp`), which have no decoder there.
fn native_decoder<'a>(reader: impl BufRead + Seek + 'a, format: ImageFormat) -> Result<impl ImageDecoder + 'a> {
    let image_format = format
        .to_image_format()
        .expect("native formats map to image::ImageFormat");
    Ok(ImageReader::with_format(reader, image_format).into_decoder()?)
}

/// Reads the metadata of the image in `reader` without decoding its pixels. The one path for every format, RAW
/// included. JPEG and the dedicated codecs read all of `reader`; the rest read only what they need.
pub(super) fn read_metadata_any(mut reader: impl BufRead + Seek, format: DecodeFormat) -> Result<Metadata> {
    match format {
        #[cfg(feature = "image-raw")]
        DecodeFormat::Raw => super::raw::dispatch::read_raw_metadata(&mut reader),
        DecodeFormat::Image(ImageFormat::Avif) => Ok(::avif::AvifDecoder::new(reader)
            .and_then(stored_metadata)
            .map_err(::avif::AvifError::from)?),
        DecodeFormat::Image(ImageFormat::Heif) => {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            let mut decoder = ::heif::HeifDecoder::new(Cursor::new(&bytes)).map_err(::heif::HeifError::from)?;
            let mut stored = StoredMetadata::from_decoder(&mut decoder).map_err(::heif::HeifError::from)?;
            // The codec has turned the picture, and reset the orientation in the EXIF, by the time it is asked.
            let turn = container::heif_orientation(&bytes);
            stored.turn = Some(turn);
            stored.size = stored.size.map(|size| upright_size(size, turn));
            Ok(Metadata::from_stored(stored, !decoder.color_type().has_color()))
        }
        DecodeFormat::Image(ImageFormat::Jpeg) => {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            let mut decoder = native_decoder(Cursor::new(&bytes), ImageFormat::Jpeg)?;
            let mut stored = StoredMetadata::from_decoder(&mut decoder)?;
            // The decoder knows neither of XMP in two parts nor of the Photoshop resources around the IPTC.
            stored.xmp = jpeg::read_xmp(&bytes);
            stored.iptc = jpeg::read_iptc(&bytes);
            Ok(Metadata::from_stored(stored, !decoder.color_type().has_color()))
        }
        DecodeFormat::Image(ImageFormat::WebP) => Ok(::webp::WebpDecoder::new(reader)
            .and_then(stored_metadata)
            .map_err(::webp::WebpError::from)?),
        DecodeFormat::Image(native) => {
            let stored = read_beside_decoder(&mut reader, native)?;
            let mut decoder = native_decoder(reader, native)?;
            let mut stored = match stored {
                Some(stored) => stored,
                None => StoredMetadata::from_decoder(&mut decoder)?,
            };
            stored.size = Some(decoder.dimensions());
            Ok(Metadata::from_stored(stored, !decoder.color_type().has_color()))
        }
    }
}

/// Reads the metadata of the native formats whose `image` crate decoder misses some, and rewinds `reader` for that
/// decoder. `None` leaves the decoder to be asked, which is the answer for every other format.
///
/// TIFF keeps EXIF among its own tags, which the decoder does not collect, and the decoder fails on a profile stored
/// with the field type the ICC specification prescribes. Of a BMP it reports nothing.
fn read_beside_decoder(
    reader: &mut (impl BufRead + Seek),
    format: ImageFormat,
) -> std::io::Result<Option<StoredMetadata>> {
    let stored = match format {
        ImageFormat::Tiff => tiff_ifd::read(reader)?,
        ImageFormat::Bmp => embed::bmp_icc(reader)?.map(|icc| StoredMetadata {
            icc: Some(icc),
            ..StoredMetadata::default()
        }),
        _ => return Ok(None),
    };
    reader.rewind()?;
    Ok(stored)
}

/// [`read_beside_decoder`] for the ICC profile alone, which is all a probe reports: the outer `None` leaves the decoder
/// to be asked.
fn read_icc_beside_decoder(
    reader: &mut (impl BufRead + Seek),
    format: ImageFormat,
) -> std::io::Result<Option<Option<Vec<u8>>>> {
    let icc = match format {
        ImageFormat::Tiff => tiff_ifd::read_icc(reader)?,
        ImageFormat::Bmp => Some(embed::bmp_icc(reader)?),
        _ => return Ok(None),
    };
    reader.rewind()?;
    Ok(icc)
}

fn stored_metadata(mut decoder: impl ImageDecoder) -> ImageResult<Metadata> {
    let mut stored = StoredMetadata::from_decoder(&mut decoder)?;
    // AVIF goes by its container's own orientation rather than the one in the EXIF.
    stored.turn = Some(decoder.orientation().unwrap_or(Orientation::NoTransforms));
    Ok(Metadata::from_stored(stored, !decoder.color_type().has_color()))
}

/// Reads the gain map of the image in `bytes`, turned upright as a decode turns the picture. Formats that have none, RAW
/// included, give `None`.
pub(super) fn read_gain_map_any(bytes: &[u8], format: DecodeFormat) -> Result<Option<GainMap>> {
    match format {
        DecodeFormat::Image(ImageFormat::Jpeg) => jpeg::read_gain_map(bytes),
        DecodeFormat::Image(ImageFormat::Avif) => {
            let Some(found) = ::avif::read_gain_map(bytes)? else {
                return Ok(None);
            };
            let mut gain_map = GainMap::new(found.image, found.metadata);
            gain_map.alternate_icc = found.alternate_icc;
            gain_map.alternate_cicp = found.alternate_cicp.map(|cicp| Cicp {
                primaries: cicp.primaries,
                transfer: cicp.transfer,
                matrix: cicp.matrix,
                full_range: cicp.full_range,
            });
            let mut decoder = ::avif::AvifDecoder::new(Cursor::new(bytes)).map_err(::avif::AvifError::from)?;
            let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            Ok(Some(gain_map.turned(orientation)))
        }
        DecodeFormat::Image(ImageFormat::Heif) => {
            let Some(found) = ::heif::read_gain_map(bytes)? else {
                return Ok(None);
            };
            let mut gain_map = GainMap::new(found.image, found.metadata);
            gain_map.alternate_icc = found.alternate_icc;
            gain_map.alternate_cicp = found.alternate_cicp.map(|cicp| Cicp {
                primaries: cicp.primaries,
                transfer: cicp.transfer,
                matrix: cicp.matrix,
                full_range: cicp.full_range,
            });
            Ok(Some(gain_map))
        }
        _ => Ok(None),
    }
}

/// Reads `bytes` known to be in `format` and returns its header metadata **without decoding the pixels**,
/// routing native formats through the `image` crate's streaming decoder and `avif`/`heif`/`webp` through their
/// dedicated crates' `probe` helpers. Shared by every probe entry point.
pub(super) fn probe_with_format(bytes: &[u8], format: ImageFormat) -> Result<ImageInfo> {
    let mut info = probe_codec(bytes, format)?;
    if format == ImageFormat::WebP {
        orient(&mut info, container::webp_orientation(&mut Cursor::new(bytes)));
    }
    // `bytes` is taken to be the whole file, so running out of it means there is no profile to find.
    if matches!(format, ImageFormat::Avif | ImageFormat::Heif | ImageFormat::WebP)
        && let Ok(color) = container::color(bytes, format)
    {
        info.color_profile = color.profile;
        info.hdr = color.hdr;
    }
    Ok(info)
}

/// [`probe_with_format`] from what may be only the start of a file, without the two things that can lie further in: the
/// `avif`/`heif`/`webp` color profile, left `None` for the caller to fill in from [`container::color`], and the
/// WebP orientation, for the caller to apply from [`container::webp_orientation`].
pub(super) fn probe_codec(bytes: &[u8], format: ImageFormat) -> Result<ImageInfo> {
    let (width, height, color_type, bit_depth) = match format {
        ImageFormat::Avif => {
            let mut decoder = ::avif::AvifDecoder::new(Cursor::new(bytes)).map_err(::avif::AvifError::from)?;
            let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            let (width, height) = upright_size(decoder.dimensions(), orientation);
            (width, height, decoder.color_type(), avif_bit_depth(decoder.bit_depth()))
        }
        ImageFormat::Heif => {
            let info = ::heif::probe(bytes)?;
            (info.width, info.height, info.color_type, heif_bit_depth(info.bit_depth))
        }
        ImageFormat::WebP => {
            // WebP is always 8 bits per channel.
            let info = ::webp::probe(bytes)?;
            (info.width, info.height, info.color_type, 8)
        }
        native => return probe_native(Cursor::new(bytes), native),
    };

    Ok(ImageInfo {
        format,
        width,
        height,
        color_type,
        bit_depth,
        color_profile: None,
        hdr: None,
    })
}

/// Reads the metadata of a native-format image from `reader` **without decoding the pixels**, pulling only as much
/// of it as the header needs.
///
/// Shared by [`probe_with_format`], which reads from a byte slice, and [`probe_file`](super::probe_file), which reads
/// straight from the file so only the header comes off disk.
///
/// # Panics
///
/// If `format` is one of the formats with a dedicated codec (`avif`/`heif`/`webp`), which have no `image` crate
/// decoder to read from.
pub(super) fn probe_native(mut reader: impl BufRead + Seek, format: ImageFormat) -> Result<ImageInfo> {
    let hdr = probe_native_hdr(&mut reader, format)?;
    let stored_icc = read_icc_beside_decoder(&mut reader, format)?;
    let mut decoder = native_decoder(reader, format)?;

    // An orientation that fails to read is taken as none.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (width, height) = upright_size(decoder.dimensions(), orientation);
    let color_type = decoder.color_type();
    let bit_depth = (color_type.bits_per_pixel() / color_type.channel_count() as u16) as u8;
    // Every native decoder has the profile in hand once the header is parsed (JPEG `APP2`, PNG `iCCP`, TIFF tag
    // 34675). A profile that fails to read is reported as no profile: it is a label, not the image.
    let color_profile = match stored_icc {
        Some(icc) => icc,
        None => decoder.icc_profile().ok().flatten(),
    };
    let hdr = hdr.or_else(|| icc::transfer(color_profile.as_deref()?).and_then(Hdr::from_transfer));
    let color_profile = color_profile.and_then(|profile| icc::description(&profile));

    Ok(ImageInfo {
        format,
        width,
        height,
        color_type,
        bit_depth,
        color_profile,
        hdr,
    })
}

/// How a native-format file provides high dynamic range other than through its color profile, and rewinds `reader`.
fn probe_native_hdr(reader: &mut (impl BufRead + Seek), format: ImageFormat) -> std::io::Result<Option<Hdr>> {
    let hdr = match format {
        ImageFormat::Jpeg => jpeg::probe_hdr(reader)?,
        ImageFormat::Png => png_transfer(reader)?.and_then(Hdr::from_transfer),
        _ => return Ok(None),
    };
    reader.rewind()?;
    Ok(hdr)
}

/// The transfer code in a PNG's `cICP` chunk, which comes ahead of the pixels.
fn png_transfer(reader: &mut (impl BufRead + Seek)) -> std::io::Result<Option<u16>> {
    reader.seek(SeekFrom::Start(8))?;
    loop {
        // The length and type of a chunk, whose data a checksum of 4 bytes follows.
        let mut header = [0; 8];
        if reader.read_exact(&mut header).is_err() {
            return Ok(None);
        }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        match &header[4..] {
            b"cICP" => {
                let mut codes = [0; 2];
                return Ok(reader.read_exact(&mut codes).ok().map(|()| codes[1].into()));
            }
            b"IDAT" | b"IEND" => return Ok(None),
            _ => reader.seek(SeekFrom::Current(i64::from(length) + 4))?,
        };
    }
}

/// The size of a `width` by `height` frame once turned the way `orientation` says, which is the size a decode hands
/// back: a frame stored on its side is reported upright.
fn upright_size((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    if exif::swaps_sides(orientation) {
        (height, width)
    } else {
        (width, height)
    }
}

/// Applies `orientation` to the size in `info`.
pub(super) fn orient(info: &mut ImageInfo, orientation: Orientation) {
    (info.width, info.height) = upright_size((info.width, info.height), orientation);
}

/// Maps the `avif` crate's bit-depth enum to bits per channel. Both enums are `#[non_exhaustive]`, so the
/// catch-all keeps this compiling against future codec variants (defaulting to 8-bit).
fn avif_bit_depth(depth: ::avif::BitDepth) -> u8 {
    match depth {
        ::avif::BitDepth::Eight => 8,
        ::avif::BitDepth::Ten => 10,
        ::avif::BitDepth::Twelve => 12,
        _ => 8,
    }
}

/// Maps the `heif` crate's bit-depth enum to bits per channel. See [`avif_bit_depth`] for the catch-all rationale.
fn heif_bit_depth(depth: ::heif::BitDepth) -> u8 {
    match depth {
        ::heif::BitDepth::Eight => 8,
        ::heif::BitDepth::Ten => 10,
        ::heif::BitDepth::Twelve => 12,
        _ => 8,
    }
}

/// Resolves the caller-supplied options against the encode `format`: `None` yields the format's defaults, while
/// `Some(options)` for a different format is rejected as an [`ImageError::FormatMismatch`]. Shared by both encoders.
pub(super) fn resolve_options(format: ImageFormat, options: Option<EncodeOptions>) -> Result<EncodeOptions> {
    let options = options.unwrap_or_else(|| EncodeOptions::default_for(format));
    let actual = options.format();
    if actual == format {
        Ok(options)
    } else {
        Err(ImageError::FormatMismatch {
            expected: format,
            options: actual,
        })
    }
}

/// Returns `image` converted to a colour type the `format` encoder accepts, or `None` when it already accepts the
/// image as it stands (so the common case allocates nothing).
///
/// Every codec accepts a fixed set of colour types and answers `Unsupported` for the rest, which would otherwise make
/// an ordinary picture — a developed camera RAW is 16-bit, a grayscale PNG has no colour — unwritable in some formats.
/// The conversion loses as little as the target forces: depth is narrowed only where the encoder cannot hold it, alpha
/// is kept wherever the format has an alpha channel, and grayscale is expanded to colour only where the format has no
/// grayscale representation. So a 32-float picture written as PNG becomes 16-bit rather than 8-bit, and a
/// grayscale-with-alpha picture written as TIFF — which has no grayscale-with-alpha at any depth — becomes RGBA at its
/// original depth rather than being narrowed twice.
///
/// **BMP and JPEG are deliberately absent.** Both implement the `image` crate's own
/// [`ImageEncoder::make_compatible_img`](::image::ImageEncoder::make_compatible_img) hook, which runs inside
/// `write_with_encoder` *after* this; converting here as well would convert twice, and for JPEG to a worse result —
/// its hook sends `La8` to luma, keeping grayscale, where a generic narrowing would send it to luma-alpha first.
pub(super) fn make_compatible(image: &DynamicImage, format: ImageFormat) -> Option<DynamicImage> {
    use DynamicImage::{
        ImageLuma8, ImageLumaA8, ImageRgb8, ImageRgb16, ImageRgb32F, ImageRgba8, ImageRgba16, ImageRgba32F,
    };

    match format {
        // Their own `make_compatible_img` already covers everything — see the note above.
        ImageFormat::Bmp | ImageFormat::Jpeg => None,
        // 8- and 16-bit, with or without alpha, grayscale or colour; only the 32-float types need narrowing, and 16 is
        // as far as they have to come down.
        ImageFormat::Png | ImageFormat::Avif | ImageFormat::Heif => match image {
            ImageRgb32F(_) => Some(ImageRgb16(image.to_rgb16())),
            ImageRgba32F(_) => Some(ImageRgba16(image.to_rgba16())),
            _ => None,
        },
        // Every depth including 32-float, but no grayscale-with-alpha at any depth: alpha is what forces the move to
        // RGBA, so the depth comes along rather than being given up with it.
        ImageFormat::Tiff => match image {
            ImageLumaA8(_) => Some(ImageRgba8(image.to_rgba8())),
            DynamicImage::ImageLumaA16(_) => Some(ImageRgba16(image.to_rgba16())),
            _ => None,
        },
        // `Rgb8`/`Rgba8` only — the narrowest of the eight. Everything else is 8-bit colour, keeping alpha where the
        // source had it.
        ImageFormat::Gif => match image {
            ImageRgb8(_) | ImageRgba8(_) => None,
            other if other.color().has_alpha() => Some(ImageRgba8(other.to_rgba8())),
            other => Some(ImageRgb8(other.to_rgb8())),
        },
        // libwebp is 8-bit, which is a property of the codec rather than of this dispatch; the colour layout survives
        // untouched, so grayscale stays grayscale.
        ImageFormat::WebP => match image {
            ImageLuma8(_) | ImageLumaA8(_) | ImageRgb8(_) | ImageRgba8(_) => None,
            DynamicImage::ImageLuma16(_) => Some(ImageLuma8(image.to_luma8())),
            DynamicImage::ImageLumaA16(_) => Some(ImageLumaA8(image.to_luma_alpha8())),
            ImageRgb16(_) | ImageRgb32F(_) => Some(ImageRgb8(image.to_rgb8())),
            ImageRgba16(_) | ImageRgba32F(_) => Some(ImageRgba8(image.to_rgba8())),
            // `DynamicImage` is `#[non_exhaustive]`: a variant added later keeps its alpha and comes down to 8 bits.
            other if other.color().has_alpha() => Some(ImageRgba8(other.to_rgba8())),
            other => Some(ImageRgb8(other.to_rgb8())),
        },
    }
}

/// Whether a picture of the given `color` ends up in a `format` file as grayscale, once [`make_compatible`] and the
/// encoder are done with it. This decides which ICC profiles fit, so it has to follow what those two do.
pub(super) fn writes_grayscale(color: ColorType, format: ImageFormat) -> bool {
    !color.has_color()
        && match format {
            ImageFormat::Jpeg | ImageFormat::Png => true,
            // Grayscale with alpha is converted to RGBA above.
            ImageFormat::Tiff => !color.has_alpha(),
            // These store grayscale as color.
            ImageFormat::Bmp | ImageFormat::Gif | ImageFormat::Avif | ImageFormat::Heif | ImageFormat::WebP => false,
        }
}

/// Serializes AVIF encodes against each other.
///
/// The bundled SVT-AV1 encoder keeps per-encode global state, so two concurrent encodes with *different* options can
/// read each other's settings. Holding this for the duration of the AVIF arm is what makes [`encode_into`] safe to
/// call from several threads at once. An AVIF encode runs for tens to hundreds of milliseconds, so the lock costs
/// nothing measurable next to the work it guards.
///
/// A poisoned lock is recovered rather than propagated: the codec state is reset by the next encode either way, and a
/// panic in one caller must not make the encoder permanently unusable — the same reasoning as the `PoisonError`
/// handling in [`memo`](crate::memo) and [`o11y`](crate::o11y).
static AVIF_ENCODE: Mutex<()> = Mutex::new(());

/// Encodes `image` straight into `writer` using the codec selected by `options`.
///
/// Every codec here except BMP, GIF and TIFF takes a plain [`Write`], so the encoded bytes go to the destination as
/// they are produced rather than being accumulated first. The three that go through
/// [`DynamicImage::write_to`](::image::DynamicImage::write_to) need `Write + Seek`, so they are the only ones that
/// buffer, into a `Cursor` of their own — which keeps that requirement from reaching the caller's sink.
pub(super) fn encode_into<W: Write>(
    image: &DynamicImage,
    options: EncodeOptions,
    metadata: CheckedMetadata<'_>,
    writer: &mut W,
) -> Result<()> {
    encode_into_with(image, options, metadata, None, writer)
}

/// A gain map known to be writable, and what its metadata says.
#[derive(Debug, Clone, Copy)]
pub(super) struct CheckedGainMap<'a> {
    pub(super) gain_map: &'a GainMap,
    pub(super) parameters: &'a Parameters,
}

/// The lowest quality a gain map is written with. Its errors show up as wrong brightness over a whole area, and it is
/// small enough for the difference to cost little.
const MIN_GAIN_MAP_QUALITY: u8 = 90;

/// [`encode_into`], with a gain map beside the picture.
pub(super) fn encode_into_with<W: Write>(
    image: &DynamicImage,
    options: EncodeOptions,
    metadata: CheckedMetadata<'_>,
    gain_map: Option<CheckedGainMap<'_>>,
    writer: &mut W,
) -> Result<()> {
    let CheckedMetadata { exif, icc, xmp, iptc } = metadata;
    let owned = |block: Option<&[u8]>| block.map(<[u8]>::to_vec).unwrap_or_default();

    // Ahead of the `match`, so no codec below is reachable without it. See [`make_compatible`] for what it converts.
    let converted = make_compatible(image, options.format());
    let image = converted.as_ref().unwrap_or(image);

    match options {
        // These three need `Seek` as well, which a bare `Write` cannot offer, so they encode into a rewindable
        // buffer and the bytes are handed on from there. Done inline rather than through a second entry point that
        // called straight back into this one: the two were mutually recursive, and the compatibility step above had
        // to be stated at both ends to cover whichever was entered first.
        EncodeOptions::Bmp | EncodeOptions::Gif | EncodeOptions::Tiff => {
            let format = options
                .format()
                .to_image_format()
                .expect("bmp, gif and tiff map to image::ImageFormat");

            let mut seekable = Cursor::new(Vec::new());
            image.write_to(&mut seekable, format)?;
            let mut encoded = seekable.into_inner();
            match options {
                EncodeOptions::Bmp => {
                    if let Some(icc) = icc {
                        embed::embed_in_bmp(&mut encoded, icc)?;
                    }
                }
                EncodeOptions::Gif => embed::embed_in_gif(&mut encoded, icc, xmp),
                _ if exif.is_some() || icc.is_some() || xmp.is_some() || iptc.is_some() => {
                    tiff_ifd::embed(&mut encoded, metadata)?;
                }
                _ => {}
            }
            writer.write_all(&encoded)?;
        }
        EncodeOptions::Jpeg { quality } => {
            let at = embed::jpeg_xmp_position(exif);
            let encode = |writer: &mut dyn Write, insert: &[u8]| -> Result<()> {
                let writer = InsertAt::new(writer, at, Some(insert));
                let encoder = JpegEncoder::new_with_quality(writer, quality);
                Ok(image.write_with_encoder(with_exif_and_icc(encoder, exif, icc)?)?)
            };
            let segments = |xmp: Option<&[u8]>| {
                // Checked to be possible before anything was written.
                let mut segments = xmp.and_then(jpeg::xmp_segments).unwrap_or_default();
                segments.extend(iptc.map(jpeg::iptc_segment).unwrap_or_default());
                segments
            };

            match gain_map {
                None => encode(writer, &segments(xmp))?,
                Some(CheckedGainMap { gain_map, parameters }) => {
                    let quality = quality.max(MIN_GAIN_MAP_QUALITY);
                    let encoded = jpeg::encode_gain_map(gain_map, parameters, quality)?;
                    let xmp = xmp::with_gain_map(xmp, encoded.len());
                    jpeg::write_with_gain_map(writer, at, segments(xmp.as_deref()), &encoded, |picture, insert| {
                        encode(picture, insert)
                    })?;
                }
            }
        }
        EncodeOptions::Png { compression, filter } => {
            let xmp = xmp.map(embed::png_xmp_chunk);
            let writer = InsertAt::new(writer, embed::PNG_XMP_POSITION, xmp.as_deref());
            let encoder = PngEncoder::new_with_quality(writer, compression.into(), filter.into());
            image.write_with_encoder(with_exif_and_icc(encoder, exif, icc)?)?;
        }
        EncodeOptions::Avif {
            quality,
            speed,
            threads,
        } => {
            let mut encoder = ::avif::AvifEncoder::new(writer)
                .with_quality(quality)
                .with_speed(speed)
                .with_exif(owned(exif))
                .with_icc(owned(icc))
                .with_xmp(owned(xmp));
            if let Some(threads) = threads {
                encoder = encoder.with_threads(threads);
            }
            if let Some(CheckedGainMap { gain_map, parameters }) = gain_map {
                let (alternate_icc, alternate_cicp) = gain_map.alternate_color(parameters, icc);
                let mut converted = ::avif::GainMap::new(gain_map.image.clone(), parameters.to_bytes());
                converted.alternate_icc = alternate_icc;
                converted.alternate_cicp = alternate_cicp.map(|cicp| ::avif::Cicp {
                    primaries: cicp.primaries,
                    transfer: cicp.transfer,
                    matrix: cicp.matrix,
                    full_range: cicp.full_range,
                });
                encoder = encoder
                    .with_gain_map(converted)
                    .with_gain_map_quality(quality.max(MIN_GAIN_MAP_QUALITY));
            }
            // Held across the encode itself, not just the encoder's construction: the global state the codec keeps is
            // read as it runs.
            let _guard = AVIF_ENCODE.lock().unwrap_or_else(PoisonError::into_inner);
            image.write_with_encoder(encoder)?;
        }
        EncodeOptions::Heif {
            quality,
            preset,
            chroma,
        } => {
            let mut encoder = ::heif::HeifEncoder::new(writer)
                .with_quality(quality)
                .with_preset(preset)
                .with_chroma(chroma)
                .with_exif(owned(exif))
                .with_icc(owned(icc))
                .with_xmp(owned(xmp));
            if let Some(CheckedGainMap { gain_map, parameters }) = gain_map {
                let (alternate_icc, alternate_cicp) = gain_map.alternate_color(parameters, icc);
                let mut converted = ::heif::GainMap::new(gain_map.image.clone(), parameters.to_bytes());
                converted.alternate_icc = alternate_icc;
                converted.alternate_cicp = alternate_cicp.map(|cicp| ::heif::Cicp {
                    primaries: cicp.primaries,
                    transfer: cicp.transfer,
                    matrix: cicp.matrix,
                    full_range: cicp.full_range,
                });
                encoder = encoder
                    .with_gain_map(converted)
                    .with_gain_map_quality(quality.max(MIN_GAIN_MAP_QUALITY));
            }
            image.write_with_encoder(encoder)?;
        }
        EncodeOptions::WebP {
            quality,
            quality_alpha,
            compression,
            lossless,
            threads,
        } => {
            let encoder = ::webp::WebpEncoder::new(writer)
                .with_quality(quality)
                .with_quality_alpha(quality_alpha)
                .with_compression(compression)
                .with_lossless(lossless)
                .with_threads(threads)
                .with_exif(owned(exif))
                .with_icc(owned(icc))
                .with_xmp(owned(xmp));
            image.write_with_encoder(encoder)?;
        }
    }

    Ok(())
}

/// Hands the `image` crate's JPEG or PNG encoder the two kinds of metadata it takes.
pub(super) fn with_exif_and_icc<E: ImageEncoder>(mut encoder: E, exif: Option<&[u8]>, icc: Option<&[u8]>) -> Result<E> {
    if let Some(exif) = exif {
        encoder
            .set_exif_metadata(exif.to_vec())
            .map_err(::image::ImageError::Unsupported)?;
    }
    if let Some(icc) = icc {
        encoder
            .set_icc_profile(icc.to_vec())
            .map_err(::image::ImageError::Unsupported)?;
    }
    Ok(encoder)
}

/// Encodes `image` with a gain map, having checked first that everything can be written.
///
/// Readers disagree on how AVIF and HEIF record that a picture and its gain map are both to be turned, and some then
/// ignore the gain map. So for those the pixels are turned instead.
pub(super) fn encode_with_gain_map<W: Write>(
    image: &DynamicImage,
    format: ImageFormat,
    options: Option<EncodeOptions>,
    metadata: &Metadata,
    gain_map: &GainMap,
    writer: impl FnOnce() -> std::io::Result<W>,
) -> Result<W> {
    let options = resolve_options(format, options)?;
    let parameters = gain_map.check(format)?;

    let orientation = metadata.exif.as_deref().map_or(Orientation::NoTransforms, |exif| {
        exif::orientation(strip_exif_prefix(exif))
    });
    let turned = (format != ImageFormat::Jpeg && orientation != Orientation::NoTransforms).then(|| {
        let mut image = image.clone();
        let size = (image.width(), image.height());
        image.apply_orientation(orientation);
        let mut metadata = metadata.clone();
        metadata.exif = metadata.exif.map(|exif| {
            let mut exif = strip_exif_prefix(&exif).to_vec();
            exif::turn_upright(&mut exif, orientation, Some(size));
            exif
        });
        (image, metadata, gain_map.clone().turned(orientation))
    });
    let (image, metadata, gain_map) = match &turned {
        Some((image, metadata, gain_map)) => (image, metadata, gain_map),
        None => (image, metadata, gain_map),
    };

    let checked = metadata.check(image, format)?;
    if format == ImageFormat::Jpeg {
        // What is declared there grows the packet, so whether it still fits is only known now. The length of the gain
        // map is not, but its digits are few.
        let declared = xmp::with_gain_map(checked.xmp, u32::MAX as usize);
        if declared.is_none_or(|xmp| jpeg::xmp_segments(&xmp).is_none()) {
            return Err(ImageError::InvalidMetadata {
                kind: MetadataKind::Xmp,
                reason: "a gain map cannot be declared in it".into(),
            });
        }
    }

    let mut writer = writer()?;
    let gain_map = CheckedGainMap {
        gain_map,
        parameters: &parameters,
    };
    encode_into_with(image, options, checked, Some(gain_map), &mut writer)?;
    Ok(writer)
}

//! Reads and writes the parts of a JPEG that the `image` crate leaves out: XMP too long for one segment, IPTC, and the
//! gain map that follows the picture in the same file.
//!
//! A JPEG is a series of segments, each a marker, a 16-bit length and a body, up to the compressed data. The `APPn`
//! segments are for applications, and start with a name saying whose they are.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use ::image::DynamicImage;
use ::image::codecs::jpeg::JpegEncoder;
use ::image::metadata::Orientation;

use super::dispatch::decode_with_format;
use super::embed::{self, InsertAt, JPEG_XMP_NAMESPACE};
use super::error::Result;
use super::gain_map::{GainMap, Parameters};
use super::{Hdr, ImageFormat, exif, xmp};

const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const APP13: u8 = 0xED;

const EXTENDED_XMP: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
const MPF: &[u8] = b"MPF\0";
const ISO_GAIN_MAP: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const ICC: &[u8] = b"ICC_PROFILE\0";

/// The Photoshop resource that holds the IPTC data.
const IPTC_RESOURCE: u16 = 0x0404;
/// The largest body of a segment: its length field counts itself.
const MAX_BODY: usize = 65_535 - 2;
/// The most IPTC data that fits, after the segment's name and the 12 bytes of a resource's header.
pub(super) const MAX_IPTC: usize = MAX_BODY - PHOTOSHOP.len() - 12 - 1;
/// The largest XMP packet that fits in one segment.
pub(super) const MAX_XMP: usize = MAX_BODY - JPEG_XMP_NAMESPACE.len();
/// How much of an extended packet goes in each segment, after its name, the ID, the total length and the offset.
const EXTENDED_CHUNK: usize = 65_000;
/// The largest extended packet put back together, which is far more than any real one.
const MAX_EXTENDED: usize = 64 * 1024 * 1024;

fn segment(marker: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length = 2 + parts.iter().map(|part| part.len()).sum::<usize>();
    let mut out = vec![0xFF, marker];
    out.extend((length as u16).to_be_bytes());
    out.extend(parts.concat());
    out
}

/// The application segments ahead of the compressed data: the marker, and where the body is.
fn segments(jpeg: &[u8]) -> Vec<(u8, Range<usize>)> {
    let mut found = Vec::new();
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return found;
    }
    let mut at = 2;
    while let Some(&[0xFF, marker]) = jpeg.get(at..at + 2) {
        match marker {
            // Any number of these may pad the space between segments.
            0xFF => {
                at += 1;
                continue;
            }
            // The compressed data, or the end.
            0xDA | 0xD9 => break,
            _ => {}
        }
        let Some(&[high, low]) = jpeg.get(at + 2..at + 4) else {
            break;
        };
        let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
        if end < at + 4 || end > jpeg.len() {
            break;
        }
        found.push((marker, at + 4..end));
        at = end;
    }
    found
}

/// The bodies of the segments with the given marker and name, without the name.
fn named<'a>(jpeg: &'a [u8], marker: u8, name: &[u8]) -> Vec<&'a [u8]> {
    segments(jpeg)
        .into_iter()
        .filter(|(found, _)| *found == marker)
        .filter_map(|(_, body)| jpeg[body].strip_prefix(name))
        .collect()
}

// ── XMP and IPTC ───────────────────────────────────────────────────────────────────────────────────────────────

/// The whole XMP packet, put back together if it is in two parts.
pub(super) fn read_xmp(jpeg: &[u8]) -> Option<Vec<u8>> {
    let standard = *named(jpeg, APP1, JPEG_XMP_NAMESPACE).first()?;
    let Some(id) = xmp::extended_id(standard) else {
        return Some(standard.to_vec());
    };
    let extended = read_extended(jpeg, id.as_bytes());
    let merged = xmp::merge(standard, extended.as_deref())
        // What was found cannot be used, so leave it at not referring to it.
        .or_else(|| xmp::merge(standard, None));
    Some(merged.unwrap_or_else(|| standard.to_vec()))
}

/// The extended packet with the given ID, if all of it is there.
fn read_extended(jpeg: &[u8], id: &[u8]) -> Option<Vec<u8>> {
    let mut packet = Vec::new();
    let mut covered = 0;
    for body in named(jpeg, APP1, EXTENDED_XMP) {
        let Some(body) = body.strip_prefix(id) else { continue };
        let (&[a, b, c, d, e, f, g, h], data) = body.split_first_chunk::<8>()?;
        let total = u32::from_be_bytes([a, b, c, d]) as usize;
        let offset = u32::from_be_bytes([e, f, g, h]) as usize;
        if packet.is_empty() {
            // The parts are all in the file, so a total beyond its size is false.
            if total > MAX_EXTENDED.min(jpeg.len()) {
                return None;
            }
            packet = vec![0; total];
        }
        packet
            .get_mut(offset..offset.checked_add(data.len())?)?
            .copy_from_slice(data);
        covered += data.len();
    }
    (covered > 0 && covered == packet.len()).then_some(packet)
}

/// The segments for an XMP packet, or `None` if it is too long and cannot be split.
pub(super) fn xmp_segments(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() <= MAX_XMP {
        return Some(embed::jpeg_xmp_segment(packet));
    }
    let id = |extended: &[u8]| format!("{:X}", md5::compute(extended));
    let (standard, extended) = xmp::split(packet, MAX_XMP, id)?;
    let total = u32::try_from(extended.len()).ok()?;

    let mut out = embed::jpeg_xmp_segment(&standard);
    let id = id(&extended);
    for (i, chunk) in extended.chunks(EXTENDED_CHUNK).enumerate() {
        let offset = (i * EXTENDED_CHUNK) as u32;
        out.extend(segment(
            APP1,
            &[
                EXTENDED_XMP,
                id.as_bytes(),
                &total.to_be_bytes(),
                &offset.to_be_bytes(),
                chunk,
            ],
        ));
    }
    Some(out)
}

/// The IPTC data among the Photoshop resources. The others are left: one is a thumbnail, and one a checksum.
pub(super) fn read_iptc(jpeg: &[u8]) -> Option<Vec<u8>> {
    // Resources may run on from one segment into the next.
    let resources = named(jpeg, APP13, PHOTOSHOP).concat();
    let mut rest = resources.as_slice();
    loop {
        // A signature, the ID, a name padded to an even length with its length byte, the size, and the data, padded.
        let body = rest.strip_prefix(b"8BIM")?;
        let (id, body) = body.split_first_chunk::<2>()?;
        let name = (1 + usize::from(*body.first()?)).next_multiple_of(2);
        let (size, body) = body.get(name..)?.split_first_chunk::<4>()?;
        let size = u32::from_be_bytes(*size) as usize;
        let data = body.get(..size)?;
        if u16::from_be_bytes(*id) == IPTC_RESOURCE {
            return Some(data.to_vec());
        }
        rest = body.get(size.next_multiple_of(2)..)?;
    }
}

/// The segment for IPTC data, whose size has been checked to fit.
pub(super) fn iptc_segment(iptc: &[u8]) -> Vec<u8> {
    let padding: &[u8] = if iptc.len().is_multiple_of(2) { &[] } else { &[0] };
    segment(
        APP13,
        &[
            PHOTOSHOP,
            b"8BIM",
            &IPTC_RESOURCE.to_be_bytes(),
            &[0, 0],
            &(iptc.len() as u32).to_be_bytes(),
            iptc,
            padding,
        ],
    )
}

// ── Gain maps ──────────────────────────────────────────────────────────────────────────────────────────────────

/// The size of the MPF body, and where the parts that depend on the final file go in it.
const MPF_LENGTH: usize = 4 + 50 + 32;
const MPF_HEADER: usize = 4;
const MPF_PRIMARY_SIZE: usize = 4 + 50 + 4;
const MPF_SECOND_OFFSET: usize = 4 + 50 + 16 + 8;

/// The kinds of image an MPF index lists, in the low 24 bits of their attributes.
const MPF_PRIMARY: u32 = 0x03_0000;
const MPF_GAIN_MAP: u32 = 0x05_0000;
/// The flag for the image that stands for the group.
const MPF_REPRESENTATIVE: u32 = 0x2000_0000;

/// The gain map as a JPEG of its own, holding all there is to know about it.
pub(super) fn encode_gain_map(gain_map: &GainMap, parameters: &Parameters, quality: u8) -> Result<Vec<u8>> {
    let mut insert = embed::jpeg_xmp_segment(&parameters.to_xmp());
    insert.extend(segment(APP2, &[ISO_GAIN_MAP, &parameters.to_bytes()]));

    let mut jpeg = Vec::new();
    let writer = InsertAt::new(&mut jpeg, embed::jpeg_xmp_position(None), Some(&insert));
    let encoder = JpegEncoder::new_with_quality(writer, quality);
    let encoder = super::dispatch::with_exif_and_icc(encoder, None, gain_map.alternate_icc.as_deref())?;
    let pixels = if gain_map.image.color().has_color() {
        DynamicImage::ImageRgb8(gain_map.image.to_rgb8())
    } else {
        DynamicImage::ImageLuma8(gain_map.image.to_luma8())
    };
    pixels.write_with_encoder(encoder)?;
    Ok(jpeg)
}

/// The segments that tell a reader of the picture that a gain map of `length` bytes follows it. The MPF index, which
/// comes last, is not complete until [`append_gain_map`].
pub(super) fn gain_map_segments(length: usize) -> Vec<u8> {
    // In the picture itself, only the versions of the standard.
    let mut out = segment(APP2, &[ISO_GAIN_MAP, &[0, 0, 0, 0]]);

    // A TIFF header, and a directory of three tags: the version, the number of images, and the table of images.
    let mut index = MPF.to_vec();
    index.extend(b"MM\0*\0\0\0\x08\0\x03");
    index.extend(b"\xB0\0\0\x07\0\0\0\x040100");
    index.extend(b"\xB0\x01\0\x04\0\0\0\x01\0\0\0\x02");
    index.extend(b"\xB0\x02\0\x07\0\0\0\x20\0\0\0\x32");
    index.extend([0; 4]);
    for value in [
        MPF_REPRESENTATIVE | MPF_PRIMARY,
        0,
        0,
        0,
        MPF_GAIN_MAP,
        length as u32,
        0,
        0,
    ] {
        index.extend(value.to_be_bytes());
    }
    debug_assert_eq!(index.len(), MPF_LENGTH);
    out.extend(segment(APP2, &[&index]));
    out
}

/// Puts `gain_map` after `picture`, whose index ends at `index_end`, and completes the index.
pub(super) fn append_gain_map(picture: &mut Vec<u8>, index_end: usize, gain_map: &[u8]) {
    let index = index_end - MPF_LENGTH;
    let size = picture.len() as u32;
    // Offsets count from the header inside the index.
    let offset = size - (index + MPF_HEADER) as u32;
    picture[index + MPF_PRIMARY_SIZE..][..4].copy_from_slice(&size.to_be_bytes());
    picture[index + MPF_SECOND_OFFSET..][..4].copy_from_slice(&offset.to_be_bytes());
    picture.extend_from_slice(gain_map);
}

/// Where the JPEG that starts at `from` ends, found by its own markers. `None` if it runs out first.
///
/// An index often has this wrong, as few programs that change a file bring it up to date.
fn jpeg_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from + 2;
    loop {
        at += bytes.get(at..)?.iter().position(|&byte| byte == 0xFF)?;
        match *bytes.get(at + 1)? {
            // Padding.
            0xFF => at += 1,
            // An 0xFF in the compressed data, and markers with nothing after them.
            0x00 | 0x01 | 0xD0..=0xD8 => at += 2,
            0xD9 => return Some(at + 2),
            _ => {
                let length = bytes.get(at + 2..)?.first_chunk()?;
                at += 2 + usize::from(u16::from_be_bytes(*length)).max(2);
            }
        }
    }
}

/// The JPEGs that come after the picture, whatever is between them.
fn following_images(jpeg: &[u8]) -> impl Iterator<Item = Range<usize>> {
    let mut at = jpeg_end(jpeg, 0);
    std::iter::from_fn(move || {
        let rest = at?;
        let start = rest + jpeg[rest..].windows(3).position(|bytes| bytes == [0xFF, 0xD8, 0xFF])?;
        at = jpeg_end(jpeg, start);
        Some(start..at.unwrap_or(jpeg.len()))
    })
}

/// Where an MPF index says the other images in the file are.
fn indexed_images(jpeg: &[u8]) -> Vec<Range<usize>> {
    let Some(body) = segments(jpeg)
        .into_iter()
        .find(|(marker, body)| *marker == APP2 && jpeg[body.clone()].starts_with(MPF))
        .map(|(_, body)| body.start + MPF.len()..body.end)
    else {
        return Vec::new();
    };
    let start = body.start;
    parse_index(&jpeg[body])
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(offset, size)| {
            let from = start.checked_add(offset)?;
            if !jpeg.get(from..)?.starts_with(&[0xFF, 0xD8]) {
                return None;
            }
            let to = jpeg_end(jpeg, from).unwrap_or_else(|| from.saturating_add(size).min(jpeg.len()));
            Some(from..to)
        })
        .collect()
}

/// The offset and size of each image but the first.
fn parse_index(index: &[u8]) -> Option<Vec<(usize, usize)>> {
    let big_endian = match index.get(..4)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16 = |at: usize| {
        let bytes = *index.get(at..)?.first_chunk()?;
        Some(if big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    };
    let u32 = |at: usize| {
        let bytes = *index.get(at..)?.first_chunk()?;
        Some(if big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        } as usize)
    };

    let directory = u32(4)?;
    let entry = (0..usize::from(u16(directory)?))
        .map(|i| directory + 2 + i * 12)
        .find(|&entry| u16(entry) == Some(0xB002))?;
    let (length, table) = (u32(entry + 4)?, u32(entry + 8)?);
    (1..length / 16)
        .map(|i| {
            let image = table.checked_add(i * 16)?;
            Some((u32(image + 8)?, u32(image + 4)?))
        })
        .collect()
}

/// The parameters in a JPEG that is a gain map. This is how one is told from the other images an index may list: its
/// type there is not reliable, as libultrahdr leaves it at 0.
fn parameters(jpeg: &[u8]) -> Option<std::result::Result<Parameters, String>> {
    if let Some(metadata) = named(jpeg, APP2, ISO_GAIN_MAP).first() {
        return Some(Parameters::parse(metadata));
    }
    named(jpeg, APP1, JPEG_XMP_NAMESPACE)
        .first()
        .and_then(|packet| Parameters::from_xmp(packet))
        .map(Ok)
}

/// Reads the gain map that follows the picture in `jpeg`, turned upright with it.
pub(super) fn read_gain_map(jpeg: &[u8]) -> Result<Option<GainMap>> {
    // A program that puts something in ahead of the gain map and does not know of the index leaves it pointing at the
    // wrong place. Then look for it, though only in a picture that says it has one.
    let declared = matches!(probe_hdr(&mut Cursor::new(jpeg)), Ok(Some(_)));
    let following = declared.then(|| following_images(jpeg)).into_iter().flatten();
    for range in indexed_images(jpeg).into_iter().chain(following) {
        let secondary = &jpeg[range];
        let Some(parameters) = parameters(secondary) else {
            continue;
        };
        let parameters = parameters.map_err(super::gain_map::invalid)?;

        let mut gain_map = GainMap::new(decode_with_format(secondary, ImageFormat::Jpeg)?, parameters.to_bytes());
        gain_map.alternate_icc = read_icc(secondary);
        // Decoding turns it by its own orientation, if it has one. Most have none, and go by the picture's.
        let own = read_exif(secondary).map(exif::orientation);
        let orientation = match own {
            None | Some(Orientation::NoTransforms) => {
                read_exif(jpeg).map_or(Orientation::NoTransforms, exif::orientation)
            }
            Some(_) => Orientation::NoTransforms,
        };
        return Ok(Some(gain_map.turned(orientation)));
    }
    Ok(None)
}

fn read_exif(jpeg: &[u8]) -> Option<&[u8]> {
    named(jpeg, APP1, b"Exif\0\0").first().copied()
}

/// The profile, whose parts are numbered from 1.
fn read_icc(jpeg: &[u8]) -> Option<Vec<u8>> {
    let mut parts: Vec<_> = named(jpeg, APP2, ICC)
        .into_iter()
        .filter_map(|body| body.split_first_chunk::<2>())
        .collect();
    parts.sort_by_key(|([number, _], _)| *number);
    let count = parts.first()?.0[1];
    (parts.len() == usize::from(count)).then(|| parts.iter().flat_map(|(_, data)| data.iter().copied()).collect())
}

/// Whether the header of the JPEG in `reader` declares a gain map. Reads no further than the compressed data.
pub(super) fn probe_hdr(reader: &mut (impl Read + Seek)) -> io::Result<Option<Hdr>> {
    let mut header = [0; 2];
    if reader.read_exact(&mut header).is_err() || header != [0xFF, 0xD8] {
        return Ok(None);
    }
    loop {
        let mut start = [0; 4];
        // Running out ends the search, as does anything that is not a segment.
        if reader.read_exact(&mut start).is_err() || start[0] != 0xFF {
            return Ok(None);
        }
        if start[1] == 0xFF {
            reader.seek(SeekFrom::Current(-3))?;
            continue;
        }
        if matches!(start[1], 0xDA | 0xD9) {
            return Ok(None);
        }
        let length = u16::from_be_bytes([start[2], start[3]]).saturating_sub(2);
        if !matches!(start[1], APP1 | APP2) {
            reader.seek(SeekFrom::Current(length.into()))?;
            continue;
        }
        let mut body = Vec::new();
        reader.take(length.into()).read_to_end(&mut body)?;
        let declared = match start[1] {
            APP2 => body.starts_with(ISO_GAIN_MAP),
            _ => body
                .strip_prefix(JPEG_XMP_NAMESPACE)
                .is_some_and(xmp::declares_gain_map),
        };
        if declared {
            return Ok(Some(Hdr::GainMap));
        }
    }
}

/// Writes a picture that a gain map follows. `encode` writes the picture itself, with `insert` in it at `at`.
pub(super) fn write_with_gain_map<W: Write>(
    writer: &mut W,
    at: usize,
    mut insert: Vec<u8>,
    gain_map: &[u8],
    encode: impl FnOnce(&mut Vec<u8>, &[u8]) -> Result<()>,
) -> Result<()> {
    insert.extend(gain_map_segments(gain_map.len()));
    let mut picture = Vec::new();
    encode(&mut picture, &insert)?;
    append_gain_map(&mut picture, at + insert.len(), gain_map);
    writer.write_all(&picture)?;
    Ok(())
}

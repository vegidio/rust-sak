//! EXIF, ICC, XMP and IPTC, in and out of every format.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;

use ::image::metadata::Orientation;
use ::image::{DynamicImage, GrayAlphaImage, GrayImage, Rgb, RgbImage, RgbaImage};

use super::super::{embed, tiff_ifd};
use super::*;

const XMP: &[u8] = "<x:xmpmeta xmlns:x='adobe:ns:meta/'>é</x:xmpmeta>".as_bytes();

/// Two records: the character set, and a keyword.
const IPTC: &[u8] = b"\x1C\x01\x5A\0\x03\x1B%G\x1C\x02\x19\0\x04hawk";

const EXIF_IFD: u16 = 34665;
const GPS_IFD: u16 = 34853;
const INTEROP_IFD: u16 = 40965;

// ── Fixtures ──────────────────────────────────────────────────────────────────────────────────────────────────

/// A tag for [`exif_block`]: number, type, count, and value already in the block's byte order.
type Tag = (u16, u16, u32, Vec<u8>);

/// An EXIF block with a camera make, `orientation`, and EXIF, GPS and interoperability directories holding a value of
/// every width. Written by hand, so the module's own writer is not what its reader is checked against.
pub(super) fn exif_block(big_endian: bool, orientation: u16) -> Vec<u8> {
    let u16s = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
    let u32s = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
    let ratio = |n, d| [u32s(n), u32s(d)].concat();

    let mut block = if big_endian { b"MM\0*" } else { b"II*\0" }.to_vec();
    block.extend(u32s(8));

    // Each directory is followed by its long values, then by the next directory.
    let mut directory = |tags: Vec<Tag>, next: Option<u16>| {
        let start = block.len();
        let mut values = Vec::new();
        let count = tags.len() + usize::from(next.is_some());
        let values_at = start + 2 + count * 12 + 4;
        block.extend(u16s(count as u16));
        for (tag, kind, count, mut value) in tags {
            block.extend([u16s(tag), u16s(kind), u32s(count)].concat());
            if value.len() <= 4 {
                value.resize(4, 0);
                block.extend(value);
            } else {
                block.extend(u32s((values_at + values.len()) as u32));
                values.extend(value);
            }
        }
        if let Some(tag) = next {
            block.extend([u16s(tag), u16s(4), u32s(1), u32s((values_at + values.len()) as u32)].concat());
        }
        block.extend([0; 4]);
        block.extend(values);
        start
    };

    // The chain is IFD0 → EXIF → interoperability, and the GPS directory is spliced in below.
    directory(
        vec![
            (271, 2, 10, b"Test Cam\0\0".to_vec()),
            (274, 3, 1, u16s(orientation)),
            (282, 5, 1, ratio(72, 1)),
            (283, 5, 1, ratio(72, 1)),
            (296, 3, 1, u16s(2)),
            (GPS_IFD, 4, 1, u32s(0)),
        ],
        Some(EXIF_IFD),
    );
    directory(
        vec![
            (33434, 5, 1, ratio(1, 250)),
            (34855, 3, 3, [u16s(100), u16s(200), u16s(400)].concat()),
            (36864, 7, 4, b"0232".to_vec()),
        ],
        Some(INTEROP_IFD),
    );
    directory(vec![(1, 2, 4, b"R98\0".to_vec())], None);
    let gps = directory(
        vec![
            (1, 2, 2, b"N\0".to_vec()),
            (2, 5, 3, [ratio(59, 1), ratio(19, 1), ratio(4632, 100)].concat()),
        ],
        None,
    );
    // The value of the sixth entry of the directory at 8.
    block[8 + 2 + 5 * 12 + 8..][..4].copy_from_slice(&u32s(gps as u32));
    block
}

/// Every tag in an EXIF block, by the directory it is in, with its values as numbers. This is what makes two blocks laid
/// out differently, or in different byte orders, comparable.
pub(super) fn tags(exif: &[u8]) -> BTreeMap<(u16, u16), (u16, Vec<u64>)> {
    let big_endian = match &exif[..4] {
        b"MM\0*" => true,
        b"II*\0" => false,
        other => panic!("not an EXIF block: {other:?}"),
    };
    let number = |bytes: &[u8]| {
        let fold = |n: u64, b: &u8| n << 8 | u64::from(*b);
        if big_endian {
            bytes.iter().fold(0, fold)
        } else {
            bytes.iter().rev().fold(0, fold)
        }
    };

    let mut found = BTreeMap::new();
    let mut pending = vec![(0, number(&exif[4..8]) as usize)];
    while let Some((directory, at)) = pending.pop() {
        for entry in exif[at + 2..][..number(&exif[at..at + 2]) as usize * 12].chunks(12) {
            let tag = number(&entry[0..2]) as u16;
            let kind = number(&entry[2..4]) as u16;
            let (unit, units) = match kind {
                1 | 2 | 7 => (1, 1),
                3 => (2, 1),
                4 => (4, 1),
                5 => (4, 2),
                other => panic!("unexpected type {other}"),
            };
            let size = number(&entry[4..8]) as usize * unit * units;
            let value = if size <= 4 {
                &entry[8..8 + size]
            } else {
                &exif[number(&entry[8..12]) as usize..][..size]
            };
            if [EXIF_IFD, GPS_IFD, INTEROP_IFD].contains(&tag) {
                pending.push((tag, number(value) as usize));
            } else {
                found.insert((directory, tag), (kind, value.chunks(unit).map(number).collect()));
            }
        }
    }
    found
}

/// A well-formed profile for pixels in the given color space. Longer than a GIF block, to cross a boundary there.
pub(super) fn icc_profile(space: &[u8; 4]) -> Vec<u8> {
    let mut profile = color_profile::icc_v4(&[("en", &"Test profile ".repeat(20))]);
    profile[16..20].copy_from_slice(space);
    profile
}

fn everything() -> Metadata {
    Metadata::default()
        .with_exif(exif_block(false, 1))
        .with_icc(icc_profile(b"RGB "))
        .with_xmp(XMP)
        .with_iptc(IPTC)
}

/// [`everything`] but for the other three kinds.
fn only(kind: MetadataKind) -> Metadata {
    let Metadata { exif, icc, xmp, iptc } = everything();
    match kind {
        MetadataKind::Exif => Metadata::default().with_exif(exif.unwrap()),
        MetadataKind::Icc => Metadata::default().with_icc(icc.unwrap()),
        MetadataKind::Xmp => Metadata::default().with_xmp(xmp.unwrap()),
        MetadataKind::Iptc => Metadata::default().with_iptc(iptc.unwrap()),
    }
}

fn encode_with(image: &DynamicImage, format: ImageFormat, metadata: &Metadata) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    encode_writer_with_metadata(image, &mut bytes, format, None, metadata)?;
    Ok(bytes)
}

fn temp_path(name: &str, format: ImageFormat) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rust_sak_metadata_{name}_{}.{}",
        std::process::id(),
        format.extension()
    ))
}

/// Asserts that `actual` is `expected`. TIFF is the one format that rebuilds the EXIF block, so there the comparison is
/// between tags.
fn assert_same(actual: &Metadata, expected: &Metadata, format: ImageFormat) {
    if format == ImageFormat::Tiff {
        let tags = |metadata: &Metadata| metadata.exif.as_deref().map(tags);
        assert_eq!(tags(actual), tags(expected), "{format:?}");
        let others = |metadata: &Metadata| (metadata.icc.clone(), metadata.xmp.clone(), metadata.iptc.clone());
        assert_eq!(others(actual), others(expected), "{format:?}");
    } else {
        assert_eq!(actual, expected, "{format:?}");
    }
}

// ── Round trips ───────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn every_supported_kind_round_trips_in_every_format() {
    let image = sample_image_sized(64, 48);
    let mut sets = vec![everything(), Metadata::default()];
    sets.extend(MetadataKind::ALL.map(only));

    for format in ImageFormat::ALL {
        for metadata in &sets {
            let metadata = metadata.clone().retain_supported(format);
            let bytes = encode_with(&image, format, &metadata).unwrap();
            assert_same(&read_metadata_bytes(&bytes).unwrap(), &metadata, format);

            let path = temp_path("round_trip", format);
            encode_file_with_metadata(&image, &path, None, &metadata).unwrap();
            let read = read_metadata_file(&path);
            let written = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_same(&read.unwrap(), &metadata, format);
            assert_eq!(written, bytes, "{format:?}: the file and the writer differ");
        }
    }
}

#[test]
fn metadata_leaves_the_pixels_alone() {
    let rgba = DynamicImage::ImageRgba8(RgbaImage::from_fn(5, 3, |x, y| {
        ::image::Rgba([x as u8 * 50, y as u8 * 80, 7, 255 - x as u8 * 40])
    }));
    let gray = DynamicImage::ImageLuma8(GrayImage::from_fn(5, 3, |x, y| ::image::Luma([(x * 40 + y) as u8])));
    let images = [sample_image_sized(5, 3), rgba, gray, sample_image_sized(64, 48)];

    for format in ImageFormat::ALL {
        for image in &images {
            if image.width() < 64 && matches!(format, ImageFormat::Avif | ImageFormat::Heif) {
                continue; // the encoders need a larger frame
            }
            let mut metadata = everything().retain_supported(format);
            if format == ImageFormat::Png && !image.color().has_color() {
                metadata = metadata.with_icc(icc_profile(b"GRAY"));
            }
            let plain = decode_bytes(&encode(image, format)).unwrap();
            let tagged = decode_bytes(&encode_with(image, format, &metadata).unwrap()).unwrap();
            assert_eq!(plain, tagged, "{format:?} {:?}", image.color());
        }
    }
}

#[test]
fn an_embedded_profile_is_named_by_the_probe() {
    let metadata = Metadata::default().with_icc(icc_profile(b"RGB "));
    for format in ImageFormat::ALL {
        let bytes = encode_with(&sample_image_sized(64, 48), format, &metadata).unwrap();
        let name = probe_bytes(&bytes).unwrap().color_profile;
        assert!(name.unwrap_or_default().starts_with("Test profile"), "{format:?}");
    }
}

#[test]
fn a_jpeg_style_exif_prefix_is_dropped() {
    let exif = exif_block(true, 1);
    let prefixed = Metadata::default().with_exif([b"Exif\0\0", exif.as_slice()].concat());
    for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP] {
        let bytes = encode_with(&sample_image(), format, &prefixed).unwrap();
        assert_eq!(
            read_metadata_bytes(&bytes).unwrap().exif.as_ref(),
            Some(&exif),
            "{format:?}"
        );
    }
}

#[test]
fn empty_blocks_are_the_same_as_none() {
    let empty = Metadata::default().with_exif([]).with_icc([]).with_xmp([]);
    assert!(empty.is_empty());
    assert!(!everything().is_empty());
    for format in ImageFormat::ALL {
        let image = sample_image_sized(64, 48);
        assert_eq!(
            encode_with(&image, format, &empty).unwrap(),
            encode(&image, format),
            "{format:?}"
        );
    }
}

// ── Orientation ───────────────────────────────────────────────────────────────────────────────────────────────

/// Four quadrants of different colors, wider than tall, so that every turn and flip gives a different picture.
fn quadrants() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(96, 64, |x, y| match (x < 48, y < 32) {
        (true, true) => Rgb([230, 30, 30]),
        (false, true) => Rgb([30, 200, 30]),
        (true, false) => Rgb([30, 30, 230]),
        (false, false) => Rgb([220, 220, 220]),
    }))
}

/// The color in the middle of each quadrant, coarse enough to survive a lossy codec.
fn corners(image: &DynamicImage) -> [[u8; 3]; 4] {
    let rgb = image.to_rgb8();
    let (w, h) = rgb.dimensions();
    [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| rgb.get_pixel(w * x / 4, h * y / 4).0.map(|c| c / 128))
}

#[test]
fn every_orientation_is_applied_once_and_only_once() {
    let formats = ImageFormat::ALL
        .into_iter()
        .filter(|format| format.supports_metadata(MetadataKind::Exif));
    for format in formats {
        for value in 1..=8 {
            let context = format!("{format:?}, orientation {value}");
            let metadata = Metadata::default().with_exif(exif_block(value % 2 == 0, value));
            let bytes = encode_with(&quadrants(), format, &metadata).unwrap();

            let mut expected = quadrants();
            expected.apply_orientation(Orientation::from_exif(value as u8).unwrap());

            let decoded = decode_bytes(&bytes).unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                (expected.width(), expected.height()),
                "{context}"
            );
            assert_eq!(corners(&decoded), corners(&expected), "{context}");

            // The probes agree with the decode.
            for info in [
                probe_bytes(&bytes).unwrap(),
                color_profile::probe_via_file(&bytes, format),
            ] {
                assert_eq!(
                    (info.width, info.height),
                    (expected.width(), expected.height()),
                    "{context}"
                );
            }

            // What is read back says the picture is upright, so writing it out again does not turn it further.
            let metadata = read_metadata_bytes(&bytes).unwrap();
            assert_eq!(
                Orientation::from_exif_chunk(metadata.exif.as_ref().unwrap()),
                Some(Orientation::NoTransforms),
                "{context}"
            );
            let again = decode_bytes(&encode_with(&decoded, format, &metadata).unwrap()).unwrap();
            assert_eq!(corners(&again), corners(&expected), "{context}, written again");
        }
    }
}

/// The size in the EXIF follows the turn that decoding applies, whichever way the format records it.
#[test]
fn the_recorded_size_is_that_of_the_decoded_picture() {
    // The size as the only two entries of the EXIF directory, at 38, and a thumbnail directory after it.
    let entry = |tag: u16, value: u32| {
        let kind: u16 = if tag == 274 { 3 } else { 4 };
        [
            &tag.to_le_bytes()[..],
            &kind.to_le_bytes(),
            &1u32.to_le_bytes(),
            &value.to_le_bytes(),
        ]
        .concat()
    };
    let block = |orientation| {
        [
            &b"II*\0\x08\0\0\0\x02\0"[..],
            &entry(274, orientation),
            &entry(EXIF_IFD, 38),
            &68u32.to_le_bytes(),
            &[2, 0],
            &entry(0xA002, 64),
            &entry(0xA003, 48),
            &[0; 10],
        ]
        .concat()
    };

    let formats = ImageFormat::ALL
        .into_iter()
        .filter(|format| format.supports_metadata(MetadataKind::Exif));
    for format in formats {
        for value in 1..=8 {
            let metadata = Metadata::default().with_exif(block(value));
            let bytes = encode_with(&sample_image_sized(64, 48), format, &metadata).unwrap();
            let decoded = decode_bytes(&bytes).unwrap();
            let exif = read_metadata_bytes(&bytes).unwrap().exif.unwrap();
            let tags = tags(&exif);
            let size = |tag| u32::try_from(tags[&(EXIF_IFD, tag)].1[0]).unwrap();
            let context = format!("{format:?}, orientation {value}");
            assert_eq!(
                (size(0xA002), size(0xA003)),
                (decoded.width(), decoded.height()),
                "{context}"
            );
            if format != ImageFormat::Tiff {
                assert_eq!(exif[34..38] == [0; 4], value != 1, "{context}");
            }
        }
    }
}

#[test]
fn a_webp_orientation_and_profile_are_found_past_the_probe_prefix() {
    let noise = DynamicImage::ImageRgb8(RgbImage::from_fn(256, 128, |x, y| {
        let n = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
        Rgb([n as u8, (n >> 8) as u8, (n >> 16) as u8])
    }));
    let options = EncodeOptions::WebP {
        quality: 100,
        quality_alpha: 100,
        compression: 0,
        lossless: true,
        threads: false,
    };
    // The profile alone is past the prefix, so both of the things that need the rest of the file are exercised.
    let mut profile = icc_profile(b"RGB ");
    profile.resize(70_000, 0);
    let metadata = Metadata::default().with_exif(exif_block(false, 6)).with_icc(profile);

    let path = temp_path("late_exif", ImageFormat::WebP);
    encode_file_with_metadata(&noise, &path, Some(options), &metadata).unwrap();
    let info = probe_file(&path);
    let decoded = decode_file(&path);
    std::fs::remove_file(&path).unwrap();

    let (info, decoded) = (info.unwrap(), decoded.unwrap());
    assert_eq!((info.width, info.height), (128, 256));
    assert_eq!((decoded.width(), decoded.height()), (128, 256));
    assert!(info.color_profile.unwrap().starts_with("Test profile"));
}

// ── Refusals ──────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn a_kind_the_format_cannot_store_is_refused() {
    let unsupported = [
        (ImageFormat::Bmp, MetadataKind::Exif),
        (ImageFormat::Bmp, MetadataKind::Xmp),
        (ImageFormat::Bmp, MetadataKind::Iptc),
        (ImageFormat::Gif, MetadataKind::Exif),
        (ImageFormat::Gif, MetadataKind::Iptc),
        (ImageFormat::Png, MetadataKind::Iptc),
        (ImageFormat::Avif, MetadataKind::Iptc),
        (ImageFormat::Heif, MetadataKind::Iptc),
        (ImageFormat::WebP, MetadataKind::Iptc),
    ];
    for format in ImageFormat::ALL {
        for kind in MetadataKind::ALL {
            let supported = !unsupported.contains(&(format, kind));
            assert_eq!(format.supports_metadata(kind), supported);

            match encode_with(&sample_image_sized(64, 48), format, &only(kind)) {
                Ok(_) => assert!(supported, "{format:?} took {kind}"),
                Err(ImageError::UnsupportedMetadata { format: f, kind: k }) => {
                    assert!(!supported && (f, k) == (format, kind));
                }
                Err(other) => panic!("{format:?} {kind}: {other}"),
            }
        }
    }
}

#[test]
fn a_refusal_leaves_the_existing_file_alone() {
    let path = temp_path("refused", ImageFormat::Gif);
    std::fs::write(&path, b"precious").unwrap();
    let result = encode_file_with_metadata(&sample_image(), &path, None, &everything());
    let contents = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    assert!(matches!(result, Err(ImageError::UnsupportedMetadata { .. })));
    assert_eq!(contents, b"precious");
}

/// Asserts that writing `metadata` is refused because of its `kind` block.
fn assert_invalid(image: &DynamicImage, format: ImageFormat, metadata: Metadata, kind: MetadataKind) {
    match encode_with(image, format, &metadata) {
        Err(ImageError::InvalidMetadata { kind: k, .. }) if k == kind => {}
        other => panic!("{format:?} {kind}: {:?}", other.map(|bytes| bytes.len())),
    }
}

#[test]
fn malformed_blocks_are_refused() {
    let image = sample_image_sized(64, 48);
    for format in ImageFormat::ALL {
        let icc = |icc: Vec<u8>| Metadata::default().with_icc(icc);
        assert_invalid(&image, format, icc(b"short".to_vec()), MetadataKind::Icc);
        assert_invalid(&image, format, icc(vec![0; 200]), MetadataKind::Icc);
        assert_invalid(&image, format, icc(icc_profile(b"CMYK")), MetadataKind::Icc);
        assert_invalid(&image, format, icc(icc_profile(b"GRAY")), MetadataKind::Icc);

        if format.supports_metadata(MetadataKind::Exif) {
            let exif = Metadata::default().with_exif(*b"garbage");
            assert_invalid(&image, format, exif, MetadataKind::Exif);
        }
    }

    for format in [ImageFormat::Png, ImageFormat::Gif] {
        for xmp in [&b"a\0b"[..], b"\xFF\xFE"] {
            assert_invalid(&image, format, Metadata::default().with_xmp(xmp), MetadataKind::Xmp);
        }
    }

    // A valid header that points nowhere is fine to copy, but TIFF has to take the block apart.
    let hollow = Metadata::default().with_exif(*b"II*\0\xFF\xFF\0\0");
    assert_invalid(&image, ImageFormat::Tiff, hollow, MetadataKind::Exif);
}

#[test]
fn a_grayscale_picture_takes_the_profiles_its_format_allows() {
    let gray = DynamicImage::ImageLuma8(GrayImage::new(64, 48));
    let gray_alpha = DynamicImage::ImageLumaA8(GrayAlphaImage::new(64, 48));
    let profile = |space| Metadata::default().with_icc(icc_profile(space));

    use ImageFormat::*;
    for (image, format, takes_gray, takes_rgb) in [
        (&gray, Png, true, false),
        (&gray, Jpeg, true, true),
        (&gray, Tiff, true, true),
        (&gray_alpha, Png, true, false),
        (&gray_alpha, Jpeg, true, true),
        (&gray_alpha, Tiff, false, true), // written as RGBA
        (&gray, Bmp, false, true),
        (&gray, Gif, false, true),
        (&gray, Avif, false, true),
        (&gray, Heif, false, true),
        (&gray, WebP, false, true),
    ] {
        for (space, accepted) in [(b"GRAY", takes_gray), (b"RGB ", takes_rgb)] {
            let metadata = profile(space);
            if accepted {
                let bytes = encode_with(image, format, &metadata).unwrap();
                assert_eq!(read_metadata_bytes(&bytes).unwrap(), metadata, "{format:?}");
            } else {
                assert_invalid(image, format, metadata, MetadataKind::Icc);
            }
        }
    }
}

#[test]
fn a_jpeg_takes_blocks_up_to_its_segment_size() {
    let mut exif = exif_block(false, 1);
    exif.resize(65_527, 0);
    let xmp = vec![b' '; 65_504];
    let full = Metadata::default().with_exif(exif.clone()).with_xmp(xmp.clone());
    let bytes = encode_with(&sample_image(), ImageFormat::Jpeg, &full).unwrap();
    assert_eq!(read_metadata_bytes(&bytes).unwrap(), full);
    assert_eq!(decode_bytes(&bytes).unwrap().width(), 8);

    exif.push(0);
    let exif = Metadata::default().with_exif(exif);
    assert_invalid(&sample_image(), ImageFormat::Jpeg, exif, MetadataKind::Exif);
    let xmp = Metadata::default().with_xmp([xmp, vec![b' ']].concat());
    assert_invalid(&sample_image(), ImageFormat::Jpeg, xmp, MetadataKind::Xmp);
}

#[test]
fn a_profile_for_other_pixels_is_not_read() {
    // Written straight through the encoder, since this module would refuse to.
    use ::image::ImageEncoder;
    let mut bytes = Vec::new();
    let mut encoder = ::image::codecs::jpeg::JpegEncoder::new(&mut bytes);
    encoder.set_icc_profile(icc_profile(b"CMYK")).unwrap();
    sample_image().write_with_encoder(encoder).unwrap();

    assert_eq!(read_metadata_bytes(&bytes).unwrap(), Metadata::default());
    assert!(probe_bytes(&bytes).unwrap().color_profile.is_some());
}

#[test]
fn reading_reports_the_same_errors_as_decoding() {
    assert!(matches!(
        read_metadata_bytes(b"nothing"),
        Err(ImageError::UnrecognizedFormat)
    ));
    assert!(matches!(
        read_metadata_file("picture.xyz"),
        Err(ImageError::UnknownExtension)
    ));
    assert!(matches!(
        read_metadata_file("/no/such/picture.png"),
        Err(ImageError::Io(_))
    ));
}

// ── TIFF ──────────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn a_tiff_takes_exif_in_either_byte_order() {
    for big_endian in [false, true] {
        let exif = exif_block(big_endian, 1);
        // Make, orientation, three for the resolution; exposure, ISO, version; interoperability index; latitude and its reference.
        assert_eq!(tags(&exif).len(), 11);

        let metadata = Metadata::default().with_exif(exif.clone());
        let bytes = encode_with(&sample_image(), ImageFormat::Tiff, &metadata).unwrap();
        let read = read_metadata_bytes(&bytes).unwrap().exif.unwrap();
        assert_eq!(tags(&read), tags(&exif));
    }
}

#[test]
fn a_big_endian_tiff_gives_up_its_exif() {
    // An EXIF block is itself a TIFF, just one without a picture.
    let exif = exif_block(true, 1);
    let read = tiff_ifd::read(&mut Cursor::new(&exif)).unwrap().unwrap();
    assert_eq!(tags(&read.exif.unwrap()), tags(&exif));
}

#[test]
fn a_tiff_without_descriptive_tags_has_no_exif() {
    let bytes = encode(&sample_image(), ImageFormat::Tiff);
    assert_eq!(read_metadata_bytes(&bytes).unwrap(), Metadata::default());
}

#[test]
fn damaged_tiff_directories_never_panic() {
    let read = |bytes: &[u8]| tiff_ifd::read(&mut Cursor::new(bytes)).unwrap();
    for big_endian in [false, true] {
        let exif = exif_block(big_endian, 6);
        for len in 0..exif.len() {
            read(&exif[..len]);
            tiff_ifd::is_readable_exif(&exif[..len]);
        }
        for at in 0..exif.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut damaged = exif.clone();
                damaged[at] = value;
                if let Some(exif) = read(&damaged).and_then(|metadata| metadata.exif) {
                    assert!(exif.len() < 4096, "{} bytes out of {}", exif.len(), damaged.len());
                }
            }
        }
    }

    // The EXIF, GPS and interoperability pointers all lead back to the directory they are in.
    let mut cyclic = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for tag in [EXIF_IFD, GPS_IFD, INTEROP_IFD] {
        cyclic.extend(tag.to_le_bytes());
        cyclic.extend(b"\x04\0\x01\0\0\0\x08\0\0\0");
    }
    cyclic.extend([0; 4]);
    read(&cyclic);

    // The most entries there can be, each claiming the whole file as its value.
    let mut greedy = b"II*\0\x08\0\0\0\xFF\xFF".to_vec();
    for tag in 0..=u16::MAX - 1 {
        greedy.extend(tag.to_le_bytes());
        greedy.extend(b"\x01\0");
        greedy.extend(700_000_u32.to_le_bytes());
        greedy.extend([0; 4]);
    }
    greedy.extend([0; 4]);
    assert!(
        read(&greedy)
            .unwrap()
            .exif
            .is_none_or(|exif| exif.len() <= greedy.len())
    );
}

// ── Containers ────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn truncated_files_never_panic() {
    for format in ImageFormat::ALL {
        let metadata = everything().retain_supported(format);
        let bytes = encode_with(&sample_image_sized(64, 48), format, &metadata).unwrap();
        for len in (0..bytes.len()).step_by(7) {
            let _ = read_metadata_bytes(&bytes[..len]);
            let _ = probe_bytes(&bytes[..len]);
        }
    }
}

#[test]
fn a_bmp_profile_that_runs_past_the_file_is_ignored() {
    let metadata = Metadata::default().with_icc(icc_profile(b"RGB "));
    let mut bytes = encode_with(&sample_image(), ImageFormat::Bmp, &metadata).unwrap();
    bytes.pop();
    assert_eq!(embed::bmp_icc(&mut Cursor::new(&bytes)).unwrap(), None);
    assert_eq!(decode_bytes(&bytes).unwrap(), sample_image());
}

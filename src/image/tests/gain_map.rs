//! HDR gain maps, in and out of the formats that hold them.
//!
//! The files in `fixtures` were written by macOS, each from the same HDR gradient, with a gain map of half its size.

use ::image::metadata::Orientation;
use ::image::{DynamicImage, GrayImage, Luma, Rgb, RgbImage};

use super::super::{jpeg, xmp};
use super::*;

const FORMATS: [ImageFormat; 3] = [ImageFormat::Jpeg, ImageFormat::Avif, ImageFormat::Heif];

fn picture() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(128, 96, |x, y| Rgb([x as u8 * 2, y as u8 * 2, 90])))
}

/// Brighter to the right and the bottom, so that every way of turning it is told apart.
fn gray() -> DynamicImage {
    DynamicImage::ImageLuma8(GrayImage::from_fn(64, 48, |x, y| Luma([(x * 3 + y) as u8])))
}

fn color() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(64, 48, |x, y| Rgb([x as u8 * 3, y as u8 * 4, 128])))
}

/// ISO 21496-1 metadata, written by hand: gains from -0.5 up to 2.3 or so, for one channel or three.
fn parameters(multichannel: bool, flags: u8) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 0, flags | if multichannel { 0x80 } else { 0 }];
    let mut push = |n: i32, d: u32| {
        bytes.extend(n.to_be_bytes());
        bytes.extend(d.to_be_bytes());
    };
    push(0, 1);
    push(23, 10);
    for channel in 0..if multichannel { 3 } else { 1 } {
        for (n, d) in [(-1, 2), (23 + channel, 10), (1, 1), (1, 64), (1, 64)] {
            push(n, d);
        }
    }
    bytes
}

fn encode(format: ImageFormat, metadata: &Metadata, gain_map: &GainMap) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    encode_writer_with_gain_map(&picture(), &mut bytes, format, None, metadata, gain_map)?;
    Ok(bytes)
}

fn error(a: &DynamicImage, b: &DynamicImage) -> f64 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    let (a, b) = (a.to_rgb8(), b.to_rgb8());
    let total: u64 = a.iter().zip(b.iter()).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    total as f64 / a.len() as f64
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/src/image/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn a_gain_map_roundtrips_in_every_format_that_holds_one() {
    for format in ImageFormat::ALL {
        assert_eq!(format.supports_gain_map(), FORMATS.contains(&format));
    }
    for format in FORMATS {
        for (image, multichannel) in [(gray(), false), (color(), true)] {
            let written = GainMap::new(image, parameters(multichannel, 0x40));
            let metadata = Metadata::default()
                .with_icc(metadata::icc_profile(b"RGB "))
                .with_xmp("<x:xmpmeta xmlns:x='adobe:ns:meta/'><r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'/></x:xmpmeta>");
            let bytes = encode(format, &metadata, &written).unwrap();

            let read = read_gain_map_bytes(&bytes).unwrap().expect("a gain map");
            assert_eq!(read.metadata, written.metadata, "{format:?}");
            assert_eq!(read.image.color(), written.image.color(), "{format:?}");
            let error = error(&read.image, &written.image);
            assert!(error < 3.0, "{format:?}: {error}");

            assert_eq!(probe_bytes(&bytes).unwrap().hdr, Some(Hdr::GainMap), "{format:?}");
            assert_eq!(color_profile::probe_via_file(&bytes, format).hdr, Some(Hdr::GainMap));
            assert_eq!(read_metadata_bytes(&bytes).unwrap().icc, metadata.icc, "{format:?}");
        }
    }
}

#[test]
fn the_picture_is_what_it_would_be_without_a_gain_map() {
    for format in FORMATS {
        let mut plain = Vec::new();
        encode_writer(&picture(), &mut plain, format, None).unwrap();
        assert_eq!(read_gain_map_bytes(&plain).unwrap(), None);
        assert_eq!(probe_bytes(&plain).unwrap().hdr, None);

        let gain_map = GainMap::new(gray(), parameters(false, 0x40));
        let bytes = encode(format, &Metadata::default(), &gain_map).unwrap();
        assert!(
            decode_bytes(&bytes).unwrap() == decode_bytes(&plain).unwrap(),
            "{format:?}"
        );
    }
}

/// From any format to any other, and still the same.
#[test]
fn a_gain_map_survives_conversion() {
    for from in FORMATS {
        let gain_map = GainMap::new(gray(), parameters(false, 0x40));
        let bytes = encode(from, &Metadata::default(), &gain_map).unwrap();
        let read = read_gain_map_bytes(&bytes).unwrap().unwrap();
        for to in FORMATS {
            let again = encode(to, &read_metadata_bytes(&bytes).unwrap(), &read).unwrap();
            let again = read_gain_map_bytes(&again).unwrap().unwrap();
            assert_eq!(again.metadata, gain_map.metadata, "{from:?} to {to:?}");
            assert!(error(&again.image, &gray()) < 4.0, "{from:?} to {to:?}");
        }
    }
}

#[test]
fn a_new_file_does_not_claim_the_gain_map_of_its_source() {
    let gain_map = GainMap::new(gray(), parameters(false, 0x40));
    let mut sources = vec![fixture("gain_map.jpg")];
    sources.extend(FORMATS.map(|format| encode(format, &Metadata::default(), &gain_map).unwrap()));

    for source in sources {
        let metadata = read_metadata_bytes(&source).unwrap();
        for format in FORMATS {
            let mut bytes = Vec::new();
            encode_writer_with_metadata(&picture(), &mut bytes, format, None, &metadata).unwrap();
            assert_eq!(probe_bytes(&bytes).unwrap().hdr, None, "{format:?}");
            assert_eq!(read_gain_map_bytes(&bytes).unwrap(), None, "{format:?}");
        }
    }
}

#[test]
fn a_gain_map_is_turned_with_its_picture() {
    let gain_map = GainMap::new(gray(), parameters(false, 0x40));
    for format in FORMATS {
        for value in 1..=8 {
            let orientation = Orientation::from_exif(value).unwrap();
            let exif = metadata::exif_block(false, value.into());
            let bytes = encode(format, &Metadata::default().with_exif(exif), &gain_map).unwrap();

            let mut expected = (picture(), gray());
            expected.0.apply_orientation(orientation);
            expected.1.apply_orientation(orientation);
            let context = format!("{format:?}, orientation {value}");
            let read = read_gain_map_bytes(&bytes).unwrap().unwrap();
            assert!(error(&read.image, &expected.1) < 3.0, "{context}");
            assert!(error(&decode_bytes(&bytes).unwrap(), &expected.0) < 12.0, "{context}");
        }
    }
}

#[test]
fn files_from_macos_are_read() {
    for (name, turned) in [
        ("gain_map.jpg", false),
        ("gain_map.avif", false),
        ("gain_map_turned.jpg", true),
        ("gain_map_turned.heic", true),
    ] {
        let bytes = fixture(name);
        let image = decode_bytes(&bytes).unwrap();
        let gain_map = read_gain_map_bytes(&bytes).unwrap().expect(name);
        let size = |image: &DynamicImage| (image.width(), image.height());
        let expected = if turned {
            ((200, 320), (100, 160))
        } else {
            ((320, 200), (160, 100))
        };
        assert_eq!((size(&image), size(&gain_map.image)), expected, "{name}");
        assert_eq!(probe_bytes(&bytes).unwrap().hdr, Some(Hdr::GainMap), "{name}");

        // The gradient gets brighter towards one corner, in the picture and in its gain map alike.
        let corners = |image: &DynamicImage| {
            let luma = image.to_luma8();
            let (w, h) = luma.dimensions();
            [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)].map(|(x, y)| luma.get_pixel(x, y).0[0])
        };
        let brightest = |values: [u8; 4]| (0..4).max_by_key(|&i| values[i]).unwrap();
        let darkest = |values: [u8; 4]| (0..4).min_by_key(|&i| values[i]).unwrap();
        let (picture, gains) = (corners(&image), corners(&gain_map.image));
        assert_eq!(brightest(gains), brightest(picture), "{name}: {gains:?}, {picture:?}");
        assert_eq!(darkest(gains), darkest(picture), "{name}: {gains:?}, {picture:?}");
    }
}

/// Programs that change a file rarely bring the index of its images up to date.
#[test]
fn a_gain_map_is_found_where_the_index_is_wrong() {
    let bytes = fixture("gain_map.jpg");
    let expected = read_gain_map_bytes(&bytes).unwrap().unwrap();
    let body = bytes.windows(4).position(|bytes| bytes == b"MPF\0").unwrap();
    let after_index = body - 2 + usize::from(u16::from_be_bytes([bytes[body - 2], bytes[body - 1]]));
    let second = body
        + 4
        + bytes[body..]
            .windows(3)
            .skip(4)
            .position(|b| b == [0xFF, 0xD8, 0xFF])
            .unwrap();
    let insert = |at: usize, what: &[u8]| [&bytes[..at], what, &bytes[at..]].concat();

    let mut other = Vec::new();
    encode_writer(&picture(), &mut other, ImageFormat::Jpeg, None).unwrap();
    let index = bytes[body - 4..after_index].to_vec();
    let mut variants = vec![
        (
            "a comment after the index",
            insert(after_index, b"\xFF\xFE\0\x0Ccomments!!"),
        ),
        ("padding ahead of the gain map", insert(second, &[0; 100])),
        ("another picture ahead of the gain map", insert(second, &other)),
        ("something after the gain map", [bytes.as_slice(), b"more"].concat()),
        ("no index", [&bytes[..body - 4], &bytes[after_index..]].concat()),
    ];
    // The size of the gain map, which is the second image: too short, and past the end of the file.
    let little_endian = index[8..10] == *b"II";
    let size = bytes.len() - second;
    let number = |n: usize| {
        if little_endian {
            (n as u32).to_le_bytes()
        } else {
            (n as u32).to_be_bytes()
        }
    };
    let at = body
        + index
            .windows(4)
            .rposition(|bytes| bytes == number(size))
            .expect("the size")
        - 4;
    for (name, wrong) in [("too short", 700), ("too long", size * 2)] {
        let mut changed = bytes.clone();
        changed[at..at + 4].copy_from_slice(&number(wrong));
        variants.push((name, changed));
    }

    for (name, bytes) in variants {
        assert_eq!(probe_bytes(&bytes).unwrap().hdr, Some(Hdr::GainMap), "{name}");
        assert!(
            read_gain_map_bytes(&bytes).unwrap().as_ref() == Some(&expected),
            "{name}"
        );
    }

    // The picture says it has a gain map, but it was cut off.
    assert_eq!(read_gain_map_bytes(&bytes[..second]).unwrap(), None);
}

#[test]
fn what_cannot_be_written_is_refused() {
    let good = GainMap::new(gray(), parameters(false, 0x40));
    for format in ImageFormat::ALL.into_iter().filter(|format| !FORMATS.contains(format)) {
        let result = encode(format, &Metadata::default(), &good);
        assert!(
            matches!(result, Err(ImageError::UnsupportedGainMap { .. })),
            "{format:?}"
        );
    }

    let path = std::env::temp_dir().join(format!("rust_sak_gain_map_{}.jpg", std::process::id()));
    std::fs::write(&path, b"before").unwrap();
    let mut codes_only = GainMap::new(gray(), parameters(false, 0));
    codes_only.alternate_cicp = Some(Cicp {
        primaries: 9,
        transfer: 16,
        matrix: 9,
        full_range: true,
    });
    let bad = [
        GainMap::new(gray(), parameters(false, 0x40)[..60].to_vec()),
        GainMap::new(DynamicImage::new_rgb8(0, 0), parameters(false, 0x40)),
        codes_only.clone(),
    ];
    for gain_map in bad {
        let result = encode_file_with_gain_map(&picture(), &path, None, &Metadata::default(), &gain_map);
        assert!(matches!(result, Err(ImageError::InvalidGainMap { .. })));
    }
    let result = encode_file_with_gain_map(&picture(), &path, None, &Metadata::default().with_xmp("<a"), &good);
    assert!(matches!(result, Err(ImageError::InvalidMetadata { .. })));
    let untouched = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(untouched, b"before");

    // AVIF has a place for the codes.
    assert!(encode(ImageFormat::Avif, &Metadata::default(), &codes_only).is_ok());
}

#[test]
fn damaged_jpegs_never_panic() {
    let gain_map = GainMap::new(gray(), parameters(true, 0x40));
    let bytes = encode(ImageFormat::Jpeg, &Metadata::default(), &gain_map).unwrap();
    let header = bytes.len() - 1500;
    for length in (0..header).step_by(7) {
        let _ = read_gain_map_bytes(&bytes[..length]);
        let _ = jpeg::read_xmp(&bytes[..length]);
        let _ = jpeg::read_iptc(&bytes[..length]);
    }
    for at in 2..1200.min(bytes.len()) {
        for value in [0, 0x7F, 0xFF] {
            let mut damaged = bytes.clone();
            damaged[at] = value;
            let _ = jpeg::read_gain_map(&damaged);
            let _ = jpeg::probe_hdr(&mut std::io::Cursor::new(&damaged));
        }
    }
}

// ── What else a JPEG holds in parts ───────────────────────────────────────────────────────────────────────────

fn large_xmp() -> String {
    xmp::packet(&format!(
        r#"<rdf:Description rdf:about="" xmlns:p="urn:p" p:Kept="yes"><p:History>{}</p:History><p:Tiny>t</p:Tiny></rdf:Description>"#,
        "h".repeat(150_000)
    ))
}

#[test]
fn a_jpeg_keeps_xmp_longer_than_a_segment() {
    let gain_map = GainMap::new(gray(), parameters(false, 0x40));
    let metadata = Metadata::default().with_xmp(large_xmp());
    let mut plain = Vec::new();
    encode_writer_with_metadata(&picture(), &mut plain, ImageFormat::Jpeg, None, &metadata).unwrap();
    let mapped = encode(ImageFormat::Jpeg, &metadata, &gain_map).unwrap();

    for bytes in [&plain, &mapped] {
        let read = String::from_utf8(read_metadata_bytes(bytes).unwrap().xmp.unwrap()).unwrap();
        assert!(read.contains(&"h".repeat(150_000)));
        assert!(read.contains("p:Kept=\"yes\"") && read.contains("<p:Tiny>t</p:Tiny>"));
        assert!(!read.contains("HasExtendedXMP") && !read.contains("GainMap"));
        assert!(decode_bytes(bytes).is_ok());
    }
    assert!(read_gain_map_bytes(&mapped).unwrap().is_some());
    assert_eq!(probe_bytes(&mapped).unwrap().hdr, Some(Hdr::GainMap));
}

#[test]
fn iptc_is_found_among_other_photoshop_resources() {
    let iptc = b"\x1C\x02\x19\0\x04hawk".to_vec();
    // Odd in length, with a name, and split in the middle of the next resource.
    let mut resources = b"8BIM\x04\x0C\x03abc\0\0\0\x03xyz\0".to_vec();
    resources.extend(b"8BIM\x04\x04\0\0\0\0\0\x09");
    resources.extend(&iptc);
    resources.push(0);

    let mut bytes = Vec::new();
    encode_writer(&picture(), &mut bytes, ImageFormat::Jpeg, None).unwrap();
    let mut segments = Vec::new();
    for part in resources.chunks(25) {
        segments.extend([0xFF, 0xED]);
        segments.extend((part.len() as u16 + 16).to_be_bytes());
        segments.extend(b"Photoshop 3.0\0");
        segments.extend(part);
    }
    bytes.splice(20..20, segments);
    assert_eq!(read_metadata_bytes(&bytes).unwrap().iptc, Some(iptc));
}

#[test]
fn pq_and_hlg_are_told_apart_in_a_png() {
    let mut png = Vec::new();
    encode_writer(&picture(), &mut png, ImageFormat::Png, None).unwrap();
    for (transfer, hdr) in [(16, Some(Hdr::Pq)), (18, Some(Hdr::Hlg)), (13, None)] {
        let mut bytes = png.clone();
        // The probe does not check the checksum, but the decoder that comes after it does.
        let chunk = [b"cICP".as_slice(), &[9, transfer, 0, 1]].concat();
        let crc = !chunk.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
            })
        });
        bytes.splice(33..33, [&[0, 0, 0, 4], chunk.as_slice(), &crc.to_be_bytes()].concat());
        assert_eq!(probe_bytes(&bytes).unwrap().hdr, hdr);
    }
}

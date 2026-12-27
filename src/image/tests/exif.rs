//! Changing EXIF blocks without moving what is in them.

use super::metadata::{exif_block, tags};
use super::*;

const NOTE: &[u8] = b"private data with positions inside";
const THUMBNAIL: &[u8] = b"\xFF\xD8 a small copy of the picture \xFF\xD9";
const LENS: ExifTag = ExifTag::new(ExifDirectory::Photo, 0xA434);

fn position(exif: &Exif, needle: &[u8]) -> Option<usize> {
    exif.as_bytes().windows(needle.len()).position(|bytes| bytes == needle)
}

/// A block laid out the way cameras do: the thumbnail last, and a MakerNote among the other values.
fn camera_block(big_endian: bool) -> Vec<u8> {
    let u16s = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let u32s = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
    let mut block = exif_block(big_endian, 1);

    // The first of the EXIF directory's four tags becomes the MakerNote.
    let pointer = 8 + 2 + 6 * 12 + 8;
    let bytes = block[pointer..pointer + 4].try_into().unwrap();
    let photo = if big_endian {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    } as usize;
    let note = block.len() as u32;
    block.extend(NOTE);
    let entry = [&u16s(0x927C)[..], &u16s(7), &u32s(NOTE.len() as u32), &u32s(note)].concat();
    block[photo + 2..][..12].copy_from_slice(&entry);

    let thumbnail = block.len() as u32;
    block.extend(u16s(2));
    let data = thumbnail + 2 + 2 * 12 + 4;
    for (tag, value) in [(0x0201, data), (0x0202, THUMBNAIL.len() as u32)] {
        block.extend([&u16s(tag)[..], &u16s(4), &u32s(1), &u32s(value)].concat());
    }
    block.extend([0; 4]);
    block.extend(THUMBNAIL);
    block[8 + 2 + 7 * 12..][..4].copy_from_slice(&u32s(thumbnail));
    block
}

#[test]
fn tags_are_read_by_type() {
    for big_endian in [false, true] {
        let exif = Exif::parse(exif_block(big_endian, 6)).unwrap();
        assert_eq!(exif.text(ExifTag::MAKE).as_deref(), Some("Test Cam"));
        assert_eq!(exif.number(ExifTag::ORIENTATION), Some(6));
        assert_eq!(exif.text(ExifTag::new(ExifDirectory::Gps, 1)).as_deref(), Some("N"));
        assert_eq!(
            exif.text(ExifTag::new(ExifDirectory::Interop, 1)).as_deref(),
            Some("R98")
        );

        // The wrong type, several values, and nothing at all.
        assert_eq!(exif.number(ExifTag::MAKE), None);
        assert_eq!(exif.text(ExifTag::ORIENTATION), None);
        assert_eq!(exif.number(ExifTag::new(ExifDirectory::Photo, 34855)), None);
        assert_eq!(exif.text(ExifTag::MODEL), None);
        assert!(!exif.contains(ExifTag::MODEL) && exif.contains(ExifTag::MAKE));
    }
}

#[test]
fn a_change_keeps_every_other_tag_and_does_not_move_the_maker_note() {
    for big_endian in [false, true] {
        let mut exif = Exif::parse(camera_block(big_endian)).unwrap();
        let note = position(&exif, NOTE).unwrap();
        let mut expected = {
            let mut exif = exif.clone();
            assert!(exif.remove(ExifTag::MAKER_NOTE) && position(&exif, NOTE).is_none());
            tags(exif.as_bytes())
        };

        exif.set_text(ExifTag::SOFTWARE, "Editor 1.0").unwrap(); // new
        exif.set_text(ExifTag::MAKE, "A maker with a longer name").unwrap(); // longer
        exif.set_text(ExifTag::MAKE, "Short").unwrap(); // and shorter
        exif.set_text(ExifTag::OFFSET_TIME, "+04:00").unwrap(); // new, in another directory
        exif.set_text(LENS, "50").unwrap(); // short enough for the entry itself
        exif.set_size(70_000, 300).unwrap();
        exif.set_number(ExifTag::ORIENTATION, 3).unwrap();
        exif.set_number(ExifTag::new(ExifDirectory::Interop, 0x1001), 9)
            .unwrap(); // its parent is moved too
        assert_eq!(position(&exif, NOTE), Some(note));
        assert_eq!(position(&exif, b"longer name"), None);

        // Reopened, as another program would find it.
        let mut exif = Exif::parse(exif.as_bytes()).unwrap();
        assert_eq!(exif.text(ExifTag::MAKE).as_deref(), Some("Short"));
        assert_eq!(exif.text(ExifTag::OFFSET_TIME).as_deref(), Some("+04:00"));
        assert_eq!(exif.text(LENS).as_deref(), Some("50"));
        assert_eq!(exif.number(ExifTag::PIXEL_WIDTH), Some(70_000));
        assert_eq!(exif.number(ExifTag::PIXEL_HEIGHT), Some(300));

        assert!(exif.remove(ExifTag::MAKER_NOTE));
        let text = |text: &str| (2, text.bytes().chain([0]).map(u64::from).collect::<Vec<_>>());
        expected.extend([
            ((0, 271), text("Short")),
            ((0, 274), (3, vec![3])),
            ((0, 305), text("Editor 1.0")),
            ((34665, 0x9010), text("+04:00")),
            ((34665, 0xA002), (4, vec![70_000])),
            ((34665, 0xA003), (3, vec![300])),
            ((34665, 0xA434), text("50")),
            ((40965, 0x1001), (3, vec![9])),
        ]);
        assert_eq!(tags(exif.as_bytes()), expected);

        // Readers may search a directory rather than walk it.
        for directory in [ExifDirectory::Image, ExifDirectory::Photo] {
            let ids = exif.tag_ids(directory);
            assert!(ids.is_sorted() && !ids.is_empty(), "{ids:?}");
        }
    }
}

#[test]
fn the_size_is_kept_where_the_block_already_has_it() {
    let width = ExifTag::new(ExifDirectory::Image, 0x0100);
    let mut exif = Exif::new();
    exif.set_size(40, 30).unwrap();
    assert!(!exif.contains(width));

    exif.set_number(width, 1).unwrap();
    exif.set_size(50, 20).unwrap();
    assert_eq!(exif.number(width), Some(50));
    assert_eq!(exif.number(ExifTag::PIXEL_WIDTH), Some(50));
}

#[test]
fn what_is_removed_is_gone_from_the_bytes() {
    for big_endian in [false, true] {
        let block = camera_block(big_endian);
        let mut exif = Exif::parse(block.as_slice()).unwrap();
        let note = position(&exif, NOTE);

        assert!(exif.remove_thumbnail() && !exif.remove_thumbnail());
        assert_eq!(position(&exif, b"small copy"), None);
        // Its directory and its data were the end of the block.
        assert_eq!(exif.as_bytes().len(), block.len() - THUMBNAIL.len() - 30);

        let seconds = if big_endian {
            4632u32.to_be_bytes()
        } else {
            4632u32.to_le_bytes()
        };
        assert!(position(&exif, &seconds).is_some());
        assert!(exif.remove_location() && !exif.remove_location());
        assert_eq!(position(&exif, &seconds), None);
        assert!(tags(exif.as_bytes()).keys().all(|(directory, _)| *directory != 34853));

        assert!(!exif.remove(ExifTag::MODEL));
        assert_eq!(position(&exif, NOTE), note);
        assert!(exif.remove(ExifTag::new(ExifDirectory::Image, 34665)));
        assert_eq!(position(&exif, NOTE), None);
        assert_eq!(position(&exif, b"R98"), None);
        assert_eq!(exif.text(ExifTag::MAKE).as_deref(), Some("Test Cam"));
    }
}

#[test]
fn bytes_that_something_else_uses_are_left_alone() {
    // The make and the model are the same text, in the same place.
    let mut block = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for tag in [0x010Fu16, 0x0110] {
        block.extend(tag.to_le_bytes());
        block.extend(b"\x02\0\x07\0\0\0\x26\0\0\0");
    }
    block.extend([0; 4]);
    block.extend(b"Shared\0");
    let mut exif = Exif::parse(block).unwrap();

    exif.set_text(ExifTag::MAKE, "Other!").unwrap();
    assert_eq!(exif.text(ExifTag::MODEL).as_deref(), Some("Shared"));
    exif.remove(ExifTag::MAKE);
    assert_eq!(exif.text(ExifTag::MODEL).as_deref(), Some("Shared"));
}

#[test]
fn repeated_changes_do_not_make_the_block_grow() {
    let mut exif = Exif::new();
    exif.set_text(ExifTag::SOFTWARE, "Editor 1.0").unwrap();
    exif.set_text(ExifTag::DATE_TIME, "2026:12:27 10:00:00").unwrap();
    let length = exif.as_bytes().len();
    for i in 0..50 {
        exif.set_text(ExifTag::DATE_TIME, &format!("2026:12:27 10:00:{i:02}"))
            .unwrap();
        exif.set_text(ExifTag::SOFTWARE, "Editor").unwrap();
    }
    assert_eq!(exif.as_bytes().len(), length);
}

#[test]
fn a_block_can_be_made_from_nothing() {
    let mut exif = Exif::new();
    exif.set_text(ExifTag::SOFTWARE, "Editor").unwrap();
    exif.set_number(ExifTag::new(ExifDirectory::Interop, 0x1001), 640)
        .unwrap();
    exif.set_text(ExifTag::ARTIST, "Zoë").unwrap();

    let image = sample_image_sized(64, 48);
    for format in ImageFormat::ALL {
        if !format.supports_metadata(MetadataKind::Exif) {
            continue;
        }
        let metadata = Metadata::default().with_exif(exif.clone());
        let mut bytes = Vec::new();
        encode_writer_with_metadata(&image, &mut bytes, format, None, &metadata).unwrap();
        let read = Exif::parse(read_metadata_bytes(&bytes).unwrap().exif.unwrap()).unwrap();
        assert_eq!(read.text(ExifTag::ARTIST).as_deref(), Some("Zoë"), "{format:?}");
        assert_eq!(
            read.number(ExifTag::new(ExifDirectory::Interop, 0x1001)),
            Some(640),
            "{format:?}"
        );
    }
}

#[test]
fn compacting_keeps_all_but_what_cannot_be_moved() {
    for big_endian in [false, true] {
        let mut exif = Exif::parse(camera_block(big_endian)).unwrap();
        // A tag that a TIFF would not take, but which is no less part of the block.
        exif.set_number(ExifTag::new(ExifDirectory::Image, 0x0213), 1).unwrap();
        let mut padded = Vec::from(exif);
        padded.resize(Exif::MAX_JPEG_LEN + 1, 0);

        let mut exif = Exif::parse(padded).unwrap();
        let mut plain = exif.clone();
        plain.remove(ExifTag::MAKER_NOTE);
        exif.compact();
        assert!(exif.as_bytes().len() < 400);
        assert_eq!(tags(exif.as_bytes()), tags(plain.as_bytes()));
        assert_eq!((position(&exif, NOTE), position(&exif, THUMBNAIL)), (None, None));
    }
}

#[test]
fn what_cannot_be_opened_or_set_is_refused() {
    let whole = exif_block(false, 1);
    for block in [&b""[..], b"garbage", b"II*\0", b"II*\0\xFF\xFF\0\0", &whole[..40]] {
        let result = Exif::parse(block);
        assert!(
            matches!(
                result,
                Err(ImageError::InvalidMetadata {
                    kind: MetadataKind::Exif,
                    ..
                })
            ),
            "{block:?}"
        );
    }
    assert!(
        Exif::parse([b"Exif\0\0", whole.as_slice()].concat())
            .unwrap()
            .as_bytes()
            == whole
    );

    let mut exif = Exif::parse(whole.as_slice()).unwrap();
    for pointer in [34665, 34853] {
        assert!(exif.set_number(ExifTag::new(ExifDirectory::Image, pointer), 8).is_err());
    }
    assert_eq!(exif.as_bytes(), whole);
}

/// Every kind of change, one after the other.
fn change_everything(mut exif: Exif) {
    let _ = exif.set_text(ExifTag::SOFTWARE, "A program with quite a long name");
    let _ = exif.set_text(ExifTag::OFFSET_TIME, "+04:00");
    let _ = exif.set_text(ExifTag::MAKE, "Another");
    let _ = exif.set_number(ExifTag::new(ExifDirectory::Interop, 5), 70_000);
    let _ = exif.set_number(ExifTag::new(ExifDirectory::Gps, 5), 1);
    let _ = exif.set_size(1, 2);
    exif.remove_thumbnail();
    exif.remove(ExifTag::MAKER_NOTE);
    exif.remove_location();
    exif.remove(ExifTag::new(ExifDirectory::Photo, 40965));
    exif.remove(ExifTag::new(ExifDirectory::Image, 34665));
    assert!(Exif::parse(exif.as_bytes()).is_ok());
    exif.compact();
    assert!(Exif::parse(exif.as_bytes()).is_ok());
}

#[test]
fn damaged_blocks_never_panic() {
    for big_endian in [false, true] {
        let block = camera_block(big_endian);
        for length in 0..block.len() {
            if let Ok(exif) = Exif::parse(&block[..length]) {
                change_everything(exif);
            }
        }
        for at in 0..block.len() {
            // The small ones make directories and values overlap.
            for value in [0, 1, 2, 3, 4, 8, 10, 13, 20, 34, 0x7F, 0xFF] {
                let mut damaged = block.clone();
                damaged[at] = value;
                if let Ok(exif) = Exif::parse(damaged) {
                    change_everything(exif);
                }
            }
        }
    }

    // Every directory is the first one.
    let mut cyclic = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for tag in [34665u16, 34853, 40965] {
        cyclic.extend(tag.to_le_bytes());
        cyclic.extend(b"\x04\0\x01\0\0\0\x08\0\0\0");
    }
    cyclic.extend(8u32.to_le_bytes());
    change_everything(Exif::parse(cyclic).unwrap());

    // As many tags as there can be, each with nearly the whole block as its value, in every directory.
    let mut greedy = b"II*\0\x08\0\0\0\xFF\xFF".to_vec();
    for tag in 0..u16::MAX {
        let pointer = [34665, 34853, 40965].contains(&tag);
        greedy.extend(tag.to_le_bytes());
        greedy.extend(if pointer {
            b"\x04\0\x01\0\0\0"
        } else {
            b"\x01\0\0\0\x0A\0"
        });
        greedy.extend(8u32.to_le_bytes());
    }
    greedy.extend(8u32.to_le_bytes());
    let exif = Exif::parse(greedy).unwrap();
    assert!(
        exif.clone()
            .set_text(ExifTag::new(ExifDirectory::Image, u16::MAX), "one more")
            .is_err()
    );
    change_everything(exif);
}

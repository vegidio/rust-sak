//! Keeps an EXIF block true to a picture that has been turned upright.
//!
//! Every change is made in place. A MakerNote, the camera maker's private block, often refers to absolute positions, so
//! moving anything would break it.

use ::image::metadata::Orientation;

const EXIF_IFD: u16 = 0x8769;
/// Pairs of width and height: the picture's own in the Exif directory, and the ones some writers put in IFD0.
const PIXEL_SIZE: (u16, u16) = (0xA002, 0xA003);
const IMAGE_SIZE: (u16, u16) = (0x0100, 0x0101);

const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

/// The orientation `exif` records, or none.
pub(super) fn orientation(exif: &[u8]) -> Orientation {
    Orientation::from_exif_chunk(exif).unwrap_or(Orientation::NoTransforms)
}

/// Whether `orientation` exchanges width and height.
pub(super) fn swaps_sides(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    )
}

/// Updates `exif` for a picture that `orientation` has been applied to: its orientation is reset, its recorded size is
/// exchanged if the sides were, and its thumbnail, which was not turned, is unlinked.
///
/// `stored` is the size before the turn, where it is known. A recorded size that is something else is left alone, as
/// some software writes the size after the turn.
pub(super) fn turn_upright(exif: &mut [u8], orientation: Orientation, stored: Option<(u32, u32)>) {
    // An unusual type for the tag is skipped by the reader above, and by this as well.
    let _ = Orientation::remove_from_exif_chunk(exif);
    if orientation == Orientation::NoTransforms {
        return;
    }
    let Some(mut block) = Block::open(exif) else {
        return;
    };
    let Some(ifd0) = block.u32(4) else {
        return;
    };

    if swaps_sides(orientation) {
        block.swap_sizes(ifd0, IMAGE_SIZE, stored);
        let exif_ifd = block
            .find(ifd0, EXIF_IFD)
            .and_then(|entry| block.u32(entry.checked_add(8)?));
        if let Some(exif_ifd) = exif_ifd {
            block.swap_sizes(exif_ifd, PIXEL_SIZE, stored);
        }
    }

    // IFD0 ends with the offset of IFD1, which holds the thumbnail.
    if let Some(count) = block.u16(ifd0) {
        let next = ifd0 as usize + 2 + usize::from(count) * 12;
        if let Some(link) = block.bytes.get_mut(next..next + 4) {
            link.fill(0);
        }
    }
}

/// An EXIF block and its byte order. Offsets count from its start.
struct Block<'a> {
    bytes: &'a mut [u8],
    big_endian: bool,
}

impl<'a> Block<'a> {
    fn open(bytes: &'a mut [u8]) -> Option<Self> {
        let big_endian = match bytes.get(..4)? {
            b"II*\0" => false,
            b"MM\0*" => true,
            _ => return None,
        };
        Some(Self { bytes, big_endian })
    }

    fn u16(&self, at: u32) -> Option<u16> {
        let bytes = *self.bytes.get(at as usize..)?.first_chunk()?;
        Some(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32(&self, at: u32) -> Option<u32> {
        let bytes = *self.bytes.get(at as usize..)?.first_chunk()?;
        Some(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    /// Where the entry for `tag` starts in the directory at `ifd`.
    fn find(&self, ifd: u32, tag: u16) -> Option<u32> {
        let count = u32::from(self.u16(ifd)?);
        (0..count)
            .filter_map(|i| ifd.checked_add(2 + i * 12))
            .find(|&entry| self.u16(entry) == Some(tag))
    }

    /// The value of an entry that holds one number.
    fn number(&self, entry: u32) -> Option<u32> {
        if self.u32(entry.checked_add(4)?)? != 1 {
            return None;
        }
        match self.u16(entry + 2)? {
            TYPE_SHORT => self.u16(entry.checked_add(8)?).map(u32::from),
            TYPE_LONG => self.u32(entry.checked_add(8)?),
            _ => None,
        }
    }

    /// Exchanges the values of two entries, if they are the size in `stored`.
    fn swap_sizes(&mut self, ifd: u32, (width, height): (u16, u16), stored: Option<(u32, u32)>) {
        let (Some(width), Some(height)) = (self.find(ifd, width), self.find(ifd, height)) else {
            return;
        };
        let (Some(w), Some(h)) = (self.number(width), self.number(height)) else {
            return;
        };
        if stored.is_none_or(|stored| stored == (w, h)) {
            // All but the tag: the type goes with the value, as one may be a SHORT and the other a LONG.
            for i in 2..12 {
                self.bytes.swap(width as usize + i, height as usize + i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIENTATION: u16 = 0x0112;

    /// IFD0 with an orientation, a pointer to an Exif directory holding `width` (SHORT) and `height` (LONG), and a link
    /// to IFD1.
    fn block(big_endian: bool, orientation: u16, width: u16, height: u32) -> Vec<u8> {
        let u16 = |v: u16| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        let u32 = |v: u32| if big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        let entry = |tag: u16, kind: u16, value: [u8; 4]| [&u16(tag)[..], &u16(kind), &u32(1), &value].concat();
        let short = |v: u16| [u16(v)[0], u16(v)[1], 0, 0];
        [
            if big_endian { &b"MM\0*"[..] } else { b"II*\0" },
            &u32(8),
            &u16(2),
            &entry(ORIENTATION, 3, short(orientation)),
            &entry(EXIF_IFD, 4, u32(38)),
            &u32(68),
            &u16(2),
            &entry(PIXEL_SIZE.0, 3, short(width)),
            &entry(PIXEL_SIZE.1, 4, u32(height)),
            &u32(0),
            &[0; 6],
        ]
        .concat()
    }

    fn size(exif: &mut [u8]) -> (u32, u32) {
        let block = Block::open(exif).unwrap();
        let value = |tag| block.number(block.find(38, tag).unwrap()).unwrap();
        (value(PIXEL_SIZE.0), value(PIXEL_SIZE.1))
    }

    #[test]
    fn a_turn_updates_the_size_and_unlinks_the_thumbnail() {
        for big_endian in [false, true] {
            for (value, swapped) in [(1, false), (2, false), (3, false), (5, true), (6, true), (8, true)] {
                let mut exif = block(big_endian, value, 320, 200);
                let length = exif.len();
                let found = orientation(&exif);
                turn_upright(&mut exif, found, Some((320, 200)));

                assert_eq!(orientation(&exif), Orientation::NoTransforms);
                assert_eq!(
                    size(&mut exif),
                    if swapped { (200, 320) } else { (320, 200) },
                    "{value}"
                );
                assert_eq!(exif[34..38] == [0; 4], value != 1, "{value}");
                assert_eq!(exif.len(), length);
            }
        }
    }

    #[test]
    fn a_size_that_is_already_right_is_left_alone() {
        let mut exif = block(false, 6, 200, 320);
        turn_upright(&mut exif, Orientation::Rotate90, Some((320, 200)));
        assert_eq!(size(&mut exif), (200, 320));
    }

    #[test]
    fn damaged_blocks_never_panic() {
        let whole = block(false, 6, 320, 200);
        for length in 0..whole.len() {
            turn_upright(&mut whole[..length].to_vec(), Orientation::Rotate90, None);
        }
        for at in 0..whole.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                turn_upright(&mut damaged, Orientation::Rotate90, None);
            }
        }
    }
}

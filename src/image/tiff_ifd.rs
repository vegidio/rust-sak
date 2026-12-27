//! Moves metadata between TIFF files and EXIF blocks.
//!
//! An EXIF block *is* a small TIFF: a header and a directory of tags (IFD0), which points to further directories for
//! the camera settings, the GPS position and the interoperability data. A TIFF file has no block to copy, because it
//! keeps those same tags in its own IFD0, among the ones that describe its pixels. So reading EXIF from a TIFF picks
//! the descriptive tags out into a block of their own, and writing it merges them back in.
//!
//! BigTIFF is not read here.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use super::metadata::{CheckedMetadata, StoredMetadata};

pub(super) const EXIF_IFD: u16 = 34665;
pub(super) const GPS_IFD: u16 = 34853;
pub(super) const INTEROP_IFD: u16 = 40965;

const XMP: u16 = 700;
const IPTC: u16 = 33723;
const ICC_PROFILE: u16 = 34675;

pub(super) const TYPE_BYTE: u16 = 1;
pub(super) const TYPE_SHORT: u16 = 3;
pub(super) const TYPE_LONG: u16 = 4;
const TYPE_UNDEFINED: u16 = 7;

/// The IFD0 tags that say how the picture is shown rather than anything about it. Nearly every TIFF has some, so on
/// their own they do not amount to EXIF.
const DISPLAY_TAGS: [u16; 4] = [
    274, // Orientation
    282, // XResolution
    283, // YResolution
    296, // ResolutionUnit
];

/// The IFD0 tags that describe the picture. Everything else there describes the pixel layout of one particular file.
const DESCRIPTIVE_TAGS: [u16; 15] = [
    270,   // ImageDescription
    271,   // Make
    272,   // Model
    305,   // Software
    306,   // DateTime
    315,   // Artist
    316,   // HostComputer
    18246, // Rating
    18249, // RatingPercent
    33432, // Copyright
    40091, // XPTitle
    40092, // XPComment
    40093, // XPAuthor
    40094, // XPKeywords
    40095, // XPSubject
];

/// The tags whose value is, or has in it, a position in the file. Only the file they come from can follow it.
const TAGS_WITH_POSITIONS: [u16; 9] = [
    273,   // StripOffsets
    279,   // StripByteCounts
    324,   // TileOffsets
    325,   // TileByteCounts
    330,   // SubIFDs
    513,   // JPEGInterchangeFormat
    514,   // JPEGInterchangeFormatLength
    37500, // MakerNote
    59933, // OffsetSchema, by how much a MakerNote has been moved
];

/// Whether an IFD0 tag is part of an EXIF block, either itself or as the pointer to another of its directories.
fn belongs_in_exif(tag: u16) -> bool {
    DISPLAY_TAGS.contains(&tag) || DESCRIPTIVE_TAGS.contains(&tag) || matches!(tag, EXIF_IFD | GPS_IFD)
}

/// Reads the metadata from the first picture in a TIFF, or `None` when `reader` does not hold a classic TIFF.
///
/// Only the directories are read, so the pixels never come off the disk. A damaged tag is skipped; the only error is
/// `reader` failing.
pub(super) fn read(reader: &mut (impl Read + Seek)) -> io::Result<Option<StoredMetadata>> {
    let Some(mut source) = Source::open(reader)? else {
        return Ok(None);
    };
    let wanted = |tag| belongs_in_exif(tag) || matches!(tag, XMP | ICC_PROFILE | IPTC);
    let Some(mut ifd0) = source.directory(source.first, wanted)? else {
        return Ok(Some(StoredMetadata::default()));
    };

    let icc = ifd0.remove(&ICC_PROFILE).map(|value| value.data);
    let xmp = ifd0.remove(&XMP).map(|value| value.data);
    // Some writers store it as 32-bit numbers, padding the end to fill the last one.
    let iptc = ifd0.remove(&IPTC).map(|value| {
        let mut data = value.data;
        let end = data.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
        data.truncate(end.max(data.len().saturating_sub(3)));
        data
    });
    let tags = source.follow(ifd0)?;
    let exif = tags.is_descriptive().then(|| tags.into_block()).transpose()?;
    Ok(Some(StoredMetadata {
        exif,
        icc,
        xmp,
        iptc,
        ..StoredMetadata::default()
    }))
}

/// [`read`] for the ICC profile alone, leaving every other value unread. The outer `None` is again for what is not a
/// classic TIFF.
pub(super) fn read_icc(reader: &mut (impl Read + Seek)) -> io::Result<Option<Option<Vec<u8>>>> {
    let Some(mut source) = Source::open(reader)? else {
        return Ok(None);
    };
    let ifd0 = source.directory(source.first, |tag| tag == ICC_PROFILE)?;
    Ok(Some(
        ifd0.and_then(|mut ifd0| ifd0.remove(&ICC_PROFILE))
            .map(|value| value.data),
    ))
}

/// Whether an EXIF block has a directory that [`embed`] can merge.
pub(super) fn is_readable_exif(exif: &[u8]) -> bool {
    matches!(read_block(exif), Ok(Some(_)))
}

/// Adds metadata to `tiff`, a file from the `image` crate's encoder.
///
/// A new IFD0 holding the file's tags and the new ones goes at the end, and the header is pointed at it. The old one is
/// left behind, unused, at a cost of a few hundred bytes.
pub(super) fn embed(tiff: &mut Vec<u8>, metadata: CheckedMetadata<'_>) -> io::Result<()> {
    let CheckedMetadata { exif, icc, xmp, iptc } = metadata;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "unreadable TIFF directory");

    let (mut ifd0, order) = {
        let mut cursor = Cursor::new(tiff.as_slice());
        let mut source = Source::open(&mut cursor)?.ok_or_else(invalid)?;
        let ifd0 = source.directory(source.first, |_| true)?.ok_or_else(invalid)?;
        (ifd0, source.order)
    };

    if let Some(exif) = exif {
        let mut tags = read_block(exif)?.ok_or_else(invalid)?;
        tags.convert_to(order);
        ifd0.extend(tags.write_directories(tiff)?);
    }
    if let Some(xmp) = xmp {
        ifd0.insert(XMP, Value::from_bytes(TYPE_BYTE, xmp));
    }
    if let Some(iptc) = iptc {
        ifd0.insert(IPTC, Value::from_bytes(TYPE_UNDEFINED, iptc));
    }
    if let Some(icc) = icc {
        ifd0.insert(ICC_PROFILE, Value::from_bytes(TYPE_UNDEFINED, icc));
    }

    let first = write_directory(tiff, &ifd0, order)?;
    tiff[4..8].copy_from_slice(&order.u32(first));
    Ok(())
}

/// Lays an EXIF block out anew, without the thumbnail and the [`TAGS_WITH_POSITIONS`]. `None` if it is unreadable.
pub(super) fn rebuild_exif(exif: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut cursor = Cursor::new(exif);
    let Some(mut source) = Source::open(&mut cursor)? else {
        return Ok(None);
    };
    let Some(ifd0) = source.directory(source.first, |_| true)? else {
        return Ok(None);
    };
    let mut tags = source.follow(ifd0)?;
    for directory in [&mut tags.ifd0, &mut tags.exif] {
        directory.retain(|tag, _| !TAGS_WITH_POSITIONS.contains(tag));
    }
    tags.into_block().map(Some)
}

fn read_block(exif: &[u8]) -> io::Result<Option<Tags>> {
    let mut cursor = Cursor::new(exif);
    let Some(mut source) = Source::open(&mut cursor)? else {
        return Ok(None);
    };
    match source.directory(source.first, belongs_in_exif)? {
        Some(ifd0) => source.follow(ifd0).map(Some),
        None => Ok(None),
    }
}

// ── Byte order ────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    pub(super) fn u16(self, value: u16) -> [u8; 2] {
        match self {
            ByteOrder::Little => value.to_le_bytes(),
            ByteOrder::Big => value.to_be_bytes(),
        }
    }

    pub(super) fn u32(self, value: u32) -> [u8; 4] {
        match self {
            ByteOrder::Little => value.to_le_bytes(),
            ByteOrder::Big => value.to_be_bytes(),
        }
    }

    pub(super) fn read_u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            ByteOrder::Little => u16::from_le_bytes(bytes),
            ByteOrder::Big => u16::from_be_bytes(bytes),
        }
    }

    pub(super) fn read_u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            ByteOrder::Little => u32::from_le_bytes(bytes),
            ByteOrder::Big => u32::from_be_bytes(bytes),
        }
    }
}

// ── Tags ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// The tags of one directory, in the ascending order a file has to keep them in.
type Directory = BTreeMap<u16, Value>;

/// The value of one tag, held in the byte order of the file it came from.
#[derive(Debug)]
struct Value {
    kind: u16,
    count: u32,
    data: Vec<u8>,
}

impl Value {
    fn from_bytes(kind: u16, bytes: &[u8]) -> Self {
        Self {
            kind,
            count: bytes.len() as u32,
            data: bytes.to_vec(),
        }
    }

    fn pointing_to(offset: u32, order: ByteOrder) -> Self {
        Self {
            kind: TYPE_LONG,
            count: 1,
            data: order.u32(offset).to_vec(),
        }
    }

    /// The offset of the directory this value points to.
    fn pointer(&self, order: ByteOrder) -> Option<u32> {
        Some(order.read_u32(self.data.as_slice().try_into().ok()?))
    }
}

/// For a field type, the size of one value and of the units that byte order applies to. They differ for the rationals,
/// which are pairs. `None` for a type TIFF does not define.
pub(super) fn type_sizes(kind: u16) -> Option<(usize, usize)> {
    match kind {
        1 | 2 | 6 | 7 => Some((1, 1)),   // BYTE, ASCII, SBYTE, UNDEFINED
        3 | 8 => Some((2, 2)),           // SHORT, SSHORT
        4 | 9 | 11 | 13 => Some((4, 4)), // LONG, SLONG, FLOAT, IFD
        5 | 10 => Some((8, 4)),          // RATIONAL, SRATIONAL
        12 => Some((8, 8)),              // DOUBLE
        _ => None,
    }
}

/// The directories an EXIF block is made of, without the pointers between them.
#[derive(Debug)]
struct Tags {
    order: ByteOrder,
    ifd0: Directory,
    exif: Directory,
    gps: Directory,
    interop: Directory,
}

impl Tags {
    /// Whether there is anything here beyond how the picture is shown.
    fn is_descriptive(&self) -> bool {
        !self.exif.is_empty() || !self.gps.is_empty() || self.ifd0.keys().any(|tag| !DISPLAY_TAGS.contains(tag))
    }

    fn convert_to(&mut self, order: ByteOrder) {
        if self.order == order {
            return;
        }
        for directory in [&mut self.ifd0, &mut self.exif, &mut self.gps, &mut self.interop] {
            for value in directory.values_mut() {
                let unit = type_sizes(value.kind).map_or(1, |(_, unit)| unit);
                value.data.chunks_exact_mut(unit).for_each(<[u8]>::reverse);
            }
        }
        self.order = order;
    }

    /// Appends every directory but IFD0 to `out`, and returns IFD0, now pointing at them.
    fn write_directories(self, out: &mut Vec<u8>) -> io::Result<Directory> {
        let Tags {
            order,
            mut ifd0,
            mut exif,
            gps,
            interop,
        } = self;
        for (parent, tag, directory) in [(&mut exif, INTEROP_IFD, interop), (&mut ifd0, GPS_IFD, gps)] {
            if !directory.is_empty() {
                let at = write_directory(out, &directory, order)?;
                parent.insert(tag, Value::pointing_to(at, order));
            }
        }
        if !exif.is_empty() {
            let at = write_directory(out, &exif, order)?;
            ifd0.insert(EXIF_IFD, Value::pointing_to(at, order));
        }
        Ok(ifd0)
    }

    /// Lays the directories out as a standalone EXIF block.
    fn into_block(self) -> io::Result<Vec<u8>> {
        let order = self.order;
        let mut block = match order {
            ByteOrder::Little => b"II*\0".to_vec(),
            ByteOrder::Big => b"MM\0*".to_vec(),
        };
        block.extend([0; 4]);

        let ifd0 = self.write_directories(&mut block)?;
        let first = write_directory(&mut block, &ifd0, order)?;
        block[4..8].copy_from_slice(&order.u32(first));
        Ok(block)
    }
}

/// Appends a directory and its values to `out`, whose start is what offsets are counted from. Returns where it is.
fn write_directory(out: &mut Vec<u8>, entries: &Directory, order: ByteOrder) -> io::Result<u32> {
    // Offsets have to be even.
    fn align(out: &mut Vec<u8>) -> io::Result<u32> {
        if out.len() % 2 == 1 {
            out.push(0);
        }
        u32::try_from(out.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the TIFF would be larger than 4 GiB"))
    }

    let mut directory = order.u16(entries.len() as u16).to_vec();
    for (&tag, value) in entries {
        directory.extend(order.u16(tag));
        directory.extend(order.u16(value.kind));
        directory.extend(order.u32(value.count));
        // A value of up to four bytes sits in the entry itself; a longer one is referred to.
        if value.data.len() <= 4 {
            let mut inline = [0; 4];
            inline[..value.data.len()].copy_from_slice(&value.data);
            directory.extend(inline);
        } else {
            directory.extend(order.u32(align(out)?));
            out.extend(&value.data);
        }
    }
    directory.extend([0; 4]); // no directory after this one

    let at = align(out)?;
    out.extend(directory);
    Ok(at)
}

// ── Reading ───────────────────────────────────────────────────────────────────────────────────────────────────

/// A TIFF being read.
struct Source<'a, R> {
    reader: &'a mut R,
    order: ByteOrder,
    /// Where IFD0 is.
    first: u32,
    length: u64,
    /// How many more bytes of values may be read. It starts at the file's length, which is all that values can take up
    /// unless they overlap; without it a small file could claim the same megabytes thousands of times over.
    budget: u64,
}

impl<'a, R: Read + Seek> Source<'a, R> {
    fn open(reader: &'a mut R) -> io::Result<Option<Self>> {
        let length = reader.seek(SeekFrom::End(0))?;
        let mut source = Self {
            reader,
            order: ByteOrder::Little,
            first: 0,
            length,
            budget: length,
        };
        let Some(header) = source.bytes(0, 8)? else {
            return Ok(None);
        };
        source.order = match &header[..4] {
            b"II*\0" => ByteOrder::Little,
            b"MM\0*" => ByteOrder::Big,
            _ => return Ok(None),
        };
        source.first = source.order.read_u32(header[4..8].try_into().expect("four bytes"));
        Ok(Some(source))
    }

    /// The `size` bytes at `offset`, or `None` when the file does not reach that far.
    fn bytes(&mut self, offset: u32, size: u64) -> io::Result<Option<Vec<u8>>> {
        if u64::from(offset).saturating_add(size) > self.length {
            return Ok(None);
        }
        self.reader.seek(SeekFrom::Start(offset.into()))?;
        let mut bytes = vec![0; size as usize];
        self.reader.read_exact(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// The entries of the directory at `offset` whose tag is `wanted`, leaving out any that are damaged. `None` when
    /// the directory itself does not fit in the file.
    fn directory(&mut self, offset: u32, wanted: impl Fn(u16) -> bool) -> io::Result<Option<Directory>> {
        let order = self.order;
        let Some(count) = self.bytes(offset, 2)? else {
            return Ok(None);
        };
        let count = order.read_u16([count[0], count[1]]);
        let Some(table) = self.bytes(offset.saturating_add(2), u64::from(count) * 12)? else {
            return Ok(None);
        };

        let mut entries = Directory::new();
        for raw in table.as_chunks::<12>().0 {
            let tag = order.read_u16([raw[0], raw[1]]);
            let kind = order.read_u16([raw[2], raw[3]]);
            let count = order.read_u32([raw[4], raw[5], raw[6], raw[7]]);
            let value = [raw[8], raw[9], raw[10], raw[11]];

            let Some((size, _)) = type_sizes(kind).filter(|_| wanted(tag)) else {
                continue;
            };
            let size = u64::from(count) * size as u64;
            let data = if size <= 4 {
                value[..size as usize].to_vec()
            } else if size <= self.budget {
                let Some(data) = self.bytes(order.read_u32(value), size)? else {
                    continue;
                };
                self.budget -= size;
                data
            } else {
                continue;
            };
            // The first of a repeated tag wins.
            entries.entry(tag).or_insert(Value { kind, count, data });
        }
        Ok(Some(entries))
    }

    /// Replaces the pointers in `ifd0` with the directories they lead to. The nesting is fixed, so directories that
    /// point at each other cannot make this loop.
    fn follow(&mut self, mut ifd0: Directory) -> io::Result<Tags> {
        let mut exif = self.pointed_to(ifd0.remove(&EXIF_IFD))?;
        let gps = self.pointed_to(ifd0.remove(&GPS_IFD))?;
        let interop = self.pointed_to(exif.remove(&INTEROP_IFD))?;
        Ok(Tags {
            order: self.order,
            ifd0,
            exif,
            gps,
            interop,
        })
    }

    fn pointed_to(&mut self, pointer: Option<Value>) -> io::Result<Directory> {
        match pointer.and_then(|value| value.pointer(self.order)) {
            Some(offset) => Ok(self.directory(offset, |_| true)?.unwrap_or_default()),
            None => Ok(Directory::new()),
        }
    }
}

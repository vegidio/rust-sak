//! Edits EXIF blocks without moving anything in them that is kept.
//!
//! An EXIF block is a small TIFF: directories of tags, whose longer values lie elsewhere in the block and are referred to
//! by position. A MakerNote, the camera maker's private value, often has positions of its own inside, which only its
//! maker can read. So nothing is laid out anew here: a change is made in place where it fits and otherwise goes at the
//! end, and what it replaces is blanked out.

use std::ops::Range;

use ::image::metadata::Orientation;

use super::MetadataKind;
use super::error::{ImageError, Result};
use super::metadata::{JPEG_MAX_EXIF, strip_exif_prefix};
use super::tiff_ifd::{self, ByteOrder, EXIF_IFD, GPS_IFD, INTEROP_IFD, TYPE_BYTE, TYPE_LONG, TYPE_SHORT, type_sizes};

const TYPE_ASCII: u16 = 2;
/// A LONG by another name, for pointers to directories.
const TYPE_IFD: u16 = 13;

/// Where a thumbnail directory says its picture is, and how long: one JPEG, or strips of pixels.
const THUMBNAIL_DATA: [(u16, u16); 2] = [(0x0201, 0x0202), (0x0111, 0x0117)];

/// The size of the block's own header, which no value can be in.
const HEADER: usize = 8;

/// One of the directories an EXIF block sorts its tags into. The same number can mean different things in each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExifDirectory {
    /// The file and the camera: make, model, software, artist, copyright. Also called IFD0.
    Image,
    /// How the photo was taken: exposure, lens, capture dates, pixel size. Also called the Exif IFD.
    Photo,
    /// Where it was taken.
    Gps,
    /// Which conventions the file follows.
    Interop,
}

impl ExifDirectory {
    /// The tag that points to this directory, or `None` for the first one, which the header points to.
    fn pointer(self) -> Option<ExifTag> {
        match self {
            ExifDirectory::Image => None,
            ExifDirectory::Photo => Some(ExifTag::new(ExifDirectory::Image, EXIF_IFD)),
            ExifDirectory::Gps => Some(ExifTag::new(ExifDirectory::Image, GPS_IFD)),
            ExifDirectory::Interop => Some(ExifTag::new(ExifDirectory::Photo, INTEROP_IFD)),
        }
    }
}

/// A tag of an EXIF block: its number, and the directory it is in.
///
/// The tags a program most often reads or changes are constants here. Any other is made with [`ExifTag::new`], from the
/// numbers in the EXIF standard or in [ExifTool's list](https://exiftool.org/TagNames/EXIF.html).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExifTag {
    /// The directory it is in.
    pub directory: ExifDirectory,
    /// Its number.
    pub id: u16,
}

impl ExifTag {
    /// The camera's maker.
    pub const MAKE: Self = Self::new(ExifDirectory::Image, 0x010F);
    /// The camera's model.
    pub const MODEL: Self = Self::new(ExifDirectory::Image, 0x0110);
    /// How to turn the picture to show it, from 1 (as it is) to 8.
    pub const ORIENTATION: Self = Self::new(ExifDirectory::Image, 0x0112);
    /// The program that wrote the file.
    pub const SOFTWARE: Self = Self::new(ExifDirectory::Image, 0x0131);
    /// When the file was last changed, as `YYYY:MM:DD HH:MM:SS`.
    pub const DATE_TIME: Self = Self::new(ExifDirectory::Image, 0x0132);
    /// Who took the photo.
    pub const ARTIST: Self = Self::new(ExifDirectory::Image, 0x013B);
    /// The copyright notice.
    pub const COPYRIGHT: Self = Self::new(ExifDirectory::Image, 0x8298);
    /// When the photo was taken, as `YYYY:MM:DD HH:MM:SS`.
    pub const DATE_TIME_ORIGINAL: Self = Self::new(ExifDirectory::Photo, 0x9003);
    /// The time zone of [`DATE_TIME`](Self::DATE_TIME), as `+HH:MM`.
    pub const OFFSET_TIME: Self = Self::new(ExifDirectory::Photo, 0x9010);
    /// The fraction of a second of [`DATE_TIME`](Self::DATE_TIME), as its decimal digits.
    pub const SUB_SEC_TIME: Self = Self::new(ExifDirectory::Photo, 0x9290);
    /// The camera maker's private data.
    pub const MAKER_NOTE: Self = Self::new(ExifDirectory::Photo, 0x927C);
    /// The width of the picture. [`Exif::set_size`] changes it along with the height.
    pub const PIXEL_WIDTH: Self = Self::new(ExifDirectory::Photo, 0xA002);
    /// The height of the picture.
    pub const PIXEL_HEIGHT: Self = Self::new(ExifDirectory::Photo, 0xA003);
    /// The serial number of the camera.
    pub const CAMERA_SERIAL_NUMBER: Self = Self::new(ExifDirectory::Photo, 0xA431);
    /// The serial number of the lens.
    pub const LENS_SERIAL_NUMBER: Self = Self::new(ExifDirectory::Photo, 0xA435);

    /// The size of the picture as some writers put it in the first directory too.
    const IMAGE_WIDTH: Self = Self::new(ExifDirectory::Image, 0x0100);
    const IMAGE_HEIGHT: Self = Self::new(ExifDirectory::Image, 0x0101);

    /// The tag with the number `id` in `directory`.
    pub const fn new(directory: ExifDirectory, id: u16) -> Self {
        Self { directory, id }
    }

    /// The directory this tag points to, if that is what it is for.
    fn target(self) -> Option<ExifDirectory> {
        [ExifDirectory::Photo, ExifDirectory::Gps, ExifDirectory::Interop]
            .into_iter()
            .find(|directory| directory.pointer() == Some(self))
    }
}

/// An EXIF block that can be read and changed, tag by tag.
///
/// [`Metadata::exif`](super::Metadata::exif) is the block's raw bytes. Open them with [`Exif::parse`] when a new file
/// needs to say something else than the one it was made from, and put the result back:
///
/// ```
/// use rust_sak::image::{Exif, ExifTag, Metadata};
///
/// # fn main() -> rust_sak::image::Result<()> {
/// # let mut metadata = Metadata::default().with_exif(*b"II*\0\x08\0\0\0\0\0\0\0\0\0");
/// if let Some(block) = metadata.exif.take() {
///     let mut exif = Exif::parse(block)?;
///     exif.set_text(ExifTag::SOFTWARE, "My Editor 2.0")?;
///     exif.set_size(4000, 3000)?;
///     exif.remove_thumbnail();
///     metadata = metadata.with_exif(exif);
/// }
/// # Ok(())
/// # }
/// ```
///
/// **What is kept does not move.** A MakerNote often refers to positions in the block, so rewriting the block would
/// silently break it. What is removed or replaced is overwritten with zeros, not just left out of the directory, unless
/// something that is kept uses the same bytes. Only [`compact`](Exif::compact) lays the block out anew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exif {
    bytes: Vec<u8>,
    order: ByteOrder,
}

impl Default for Exif {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Exif> for Vec<u8> {
    fn from(exif: Exif) -> Self {
        exif.bytes
    }
}

impl Exif {
    /// The largest block a JPEG can hold. The other formats have no limit that matters.
    pub const MAX_JPEG_LEN: usize = JPEG_MAX_EXIF;

    /// A block with no tags.
    pub fn new() -> Self {
        Self {
            bytes: b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec(),
            order: ByteOrder::Little,
        }
    }

    /// Opens an EXIF block. A leading `Exif\0\0`, as JPEG stores, is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::InvalidMetadata`] if the header or the first directory is unreadable. Damage further in is
    /// not an error: a directory that cannot be read is treated as missing.
    pub fn parse(block: impl Into<Vec<u8>>) -> Result<Self> {
        let mut bytes = block.into();
        let prefix = bytes.len() - strip_exif_prefix(&bytes).len();
        bytes.drain(..prefix);

        let order = match bytes.get(..4) {
            Some(b"II*\0") => ByteOrder::Little,
            Some(b"MM\0*") => ByteOrder::Big,
            _ => return Err(invalid("it does not start with a TIFF header")),
        };
        let exif = Self { bytes, order };
        if exif.table(Place::In(ExifDirectory::Image)).is_none() {
            return Err(invalid("its tag directory is unreadable"));
        }
        Ok(exif)
    }

    /// The block's bytes, starting at its TIFF header.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether the block has `tag`, whatever its value.
    pub fn contains(&self, tag: ExifTag) -> bool {
        self.entry(tag).is_some()
    }

    /// The value of a tag that holds text, without the NUL that ends it. `None` if the tag is missing or holds something
    /// else.
    pub fn text(&self, tag: ExifTag) -> Option<String> {
        let entry = self.entry(tag).filter(|entry| entry.kind == TYPE_ASCII)?;
        let text = String::from_utf8_lossy(self.data(&entry)?).into_owned();
        Some(text.trim_end_matches('\0').to_owned())
    }

    /// The value of a tag that holds one whole number. `None` if the tag is missing or holds something else.
    pub fn number(&self, tag: ExifTag) -> Option<u32> {
        let entry = self.entry(tag).filter(|entry| entry.count == 1)?;
        self.numbers(&entry).first().copied()
    }

    /// Sets a tag to a text, adding it if it is missing.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::InvalidMetadata`] if `tag` is one that points to a directory, or if the directory is full.
    pub fn set_text(&mut self, tag: ExifTag, text: &str) -> Result<()> {
        let data = [text.as_bytes(), &[0]].concat();
        self.set(tag, TYPE_ASCII, data.len() as u32, &data)
    }

    /// Sets a tag to a whole number, adding it if it is missing. It is stored in the size the tag already has, and
    /// otherwise in 16 bits if it fits and in 32 if not.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::InvalidMetadata`] if `tag` is one that points to a directory, or if the directory is full.
    pub fn set_number(&mut self, tag: ExifTag, number: u32) -> Result<()> {
        let current = self.entry(tag).map(|entry| entry.kind);
        match (current, u8::try_from(number), u16::try_from(number)) {
            (Some(TYPE_BYTE), Ok(byte), _) => self.set(tag, TYPE_BYTE, 1, &[byte]),
            (Some(TYPE_LONG), ..) | (.., Err(_)) => self.set(tag, TYPE_LONG, 1, &self.order.u32(number)),
            (.., Ok(short)) => self.set(tag, TYPE_SHORT, 1, &self.order.u16(short)),
        }
    }

    /// Records the size of the picture, everywhere the block has a place for it.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::InvalidMetadata`] if a directory is full.
    pub fn set_size(&mut self, width: u32, height: u32) -> Result<()> {
        self.set_number(ExifTag::PIXEL_WIDTH, width)?;
        self.set_number(ExifTag::PIXEL_HEIGHT, height)?;
        // This pair is for uncompressed pictures, so it is only kept true where someone has put it.
        for (tag, number) in [(ExifTag::IMAGE_WIDTH, width), (ExifTag::IMAGE_HEIGHT, height)] {
            if self.contains(tag) {
                self.set_number(tag, number)?;
            }
        }
        Ok(())
    }

    /// Removes a tag and its value, and returns whether it was there. For a tag that points to a directory, that is the
    /// whole directory.
    pub fn remove(&mut self, tag: ExifTag) -> bool {
        let place = Place::In(tag.directory);
        let Some(mut table) = self.table(place) else {
            return false;
        };
        if !table.entries.iter().any(|entry| entry.tag == tag.id) {
            return false;
        }

        if let Some(target) = tag.target() {
            let mut targets = vec![Place::In(target)];
            if target == ExifDirectory::Photo {
                targets.push(Place::In(ExifDirectory::Interop));
            }
            self.erase(&targets, Vec::new());
        }
        let values = table.entries.iter().filter(|entry| entry.tag == tag.id);
        let values = values.filter_map(|entry| self.value_range(entry)).collect();
        self.free(values, |owner| owner == Owner::Value(place, tag.id));

        table.entries.retain(|entry| entry.tag != tag.id);
        let shorter = table.to_bytes(self.order);
        // Freeing cannot have cut into the table, and a shorter one fits where it was.
        let (kept, rest) = self.bytes[table.range]
            .split_at_mut_checked(shorter.len())
            .unwrap_or_default();
        kept.copy_from_slice(&shorter[..kept.len()]);
        rest.fill(0);
        true
    }

    /// Removes where the photo was taken, which is the whole [`Gps`](ExifDirectory::Gps) directory. Returns whether
    /// there was one.
    ///
    /// The place can also be recorded in the XMP, the IPTC, or a [`MAKER_NOTE`](ExifTag::MAKER_NOTE), which this leaves
    /// alone.
    pub fn remove_location(&mut self) -> bool {
        self.remove(ExifTag::new(ExifDirectory::Image, GPS_IFD))
    }

    /// Removes the small copy of the picture that most cameras add. Returns whether there was one.
    ///
    /// Do this when the picture has changed: file managers show the thumbnail instead of the picture, and a crop leaves
    /// what was cut off visible in it.
    pub fn remove_thumbnail(&mut self) -> bool {
        let Some(ifd0) = self.table(Place::In(ExifDirectory::Image)) else {
            return false;
        };
        if ifd0.next == 0 {
            return false;
        }

        let mut data = Vec::new();
        if let Some(table) = self.table(Place::Thumbnail) {
            let numbers = |tag| {
                let entry = table.entries.iter().find(|entry| entry.tag == tag);
                entry.map(|entry| self.numbers(entry)).unwrap_or_default()
            };
            for (offsets, lengths) in THUMBNAIL_DATA {
                let parts = numbers(offsets).into_iter().zip(numbers(lengths));
                data.extend(parts.filter_map(|(offset, length)| {
                    let start = offset as usize;
                    let end = start.saturating_add(length as usize).min(self.bytes.len());
                    (HEADER <= start && start < end).then_some(start..end)
                }));
            }
        }
        self.erase(&[Place::Thumbnail], data);
        let link = ifd0.range.end - 4;
        self.bytes[link..][..4].fill(0);
        true
    }

    /// Lays the block out anew, as small as it gets, for when it is over [`MAX_JPEG_LEN`](Self::MAX_JPEG_LEN).
    ///
    /// This moves everything, so what would not survive that is removed: the [`MAKER_NOTE`](ExifTag::MAKER_NOTE), the
    /// thumbnail, and tags that are damaged or refer to other parts of a file.
    pub fn compact(&mut self) {
        // Reading from memory does not fail, and a block that has been parsed has a first directory.
        if let Ok(Some(bytes)) = tiff_ifd::rebuild_exif(&self.bytes) {
            self.bytes = bytes;
        }
    }

    fn set(&mut self, tag: ExifTag, kind: u16, count: u32, data: &[u8]) -> Result<()> {
        if tag.target().is_some() {
            return Err(invalid("a tag that points to a directory cannot be given a value"));
        }
        self.put(tag, kind, count, data)
    }

    /// [`set`](Self::set) for any tag.
    fn put(&mut self, tag: ExifTag, kind: u16, count: u32, data: &[u8]) -> Result<()> {
        let place = Place::In(tag.directory);
        let mut entry = Entry {
            tag: tag.id,
            kind,
            count,
            value: [0; 4],
        };

        let Some(mut table) = self.table(place) else {
            entry.value = self.store(data, None)?;
            let table = Table {
                entries: vec![entry],
                ..Table::default()
            };
            let at = self.append(&table.to_bytes(self.order))?;
            let pointer = tag.directory.pointer().expect("a parsed block has a first directory");
            return self.put(pointer, TYPE_LONG, 1, &self.order.u32(at));
        };

        if let Some(index) = table.entries.iter().position(|entry| entry.tag == tag.id) {
            let spare = self.value_range(&table.entries[index]).filter(|range| {
                self.free(vec![range.clone()], |owner| owner == Owner::Value(place, tag.id));
                range.end <= self.bytes.len() && !self.is_shared(range, place, tag.id)
            });
            entry.value = self.store(data, spare)?;
            let at = table.range.start + 2 + index * Entry::SIZE;
            self.bytes[at..][..Entry::SIZE].copy_from_slice(&entry.to_bytes(self.order));
            return Ok(());
        }

        // A directory cannot grow where it is, so it goes to the end. If it is there already, it is cut off first.
        if table.entries.len() == usize::from(u16::MAX) {
            return Err(invalid("its tag directory is full"));
        }
        self.free(vec![table.range.clone()], |owner| owner == Owner::Table(place));
        entry.value = self.store(data, None)?;
        table.entries.push(entry);
        // The standard wants them in order, whether or not they were before.
        table.entries.sort_by_key(|entry| entry.tag);
        let at = self.append(&table.to_bytes(self.order))?;

        let link = match tag.directory.pointer() {
            None => 4,
            Some(pointer) => {
                let parent = self.table(Place::In(pointer.directory));
                let parent = parent.ok_or_else(|| invalid("its directories overlap"))?;
                let index = parent.entries.iter().position(|entry| entry.tag == pointer.id);
                let index = index.ok_or_else(|| invalid("its directories overlap"))?;
                parent.range.start + 2 + index * Entry::SIZE + 8
            }
        };
        let at = self.order.u32(at);
        self.bytes[link..][..4].copy_from_slice(&at);
        Ok(())
    }

    /// Stores a value, in `spare` if it fits there, and returns what goes in its entry: the value itself if it is short,
    /// or else where it is.
    fn store(&mut self, data: &[u8], spare: Option<Range<usize>>) -> Result<[u8; 4]> {
        if data.len() <= 4 {
            let mut inline = [0; 4];
            inline[..data.len()].copy_from_slice(data);
            return Ok(inline);
        }
        let at = match spare {
            Some(spare) if data.len() <= spare.len() => {
                self.bytes[spare.start..][..data.len()].copy_from_slice(data);
                spare.start as u32
            }
            _ => self.append(data)?,
        };
        Ok(self.order.u32(at))
    }

    /// Adds `data` at the end, and returns where. Positions have to be even.
    fn append(&mut self, data: &[u8]) -> Result<u32> {
        if self.bytes.len() % 2 == 1 {
            self.bytes.push(0);
        }
        let at = u32::try_from(self.bytes.len()).map_err(|_| invalid("it would be larger than 4 GiB"))?;
        self.bytes.extend_from_slice(data);
        Ok(at)
    }

    // ── Reading ───────────────────────────────────────────────────────────────────────────────────────────────

    fn u16(&self, at: usize) -> Option<u16> {
        Some(self.order.read_u16(*self.bytes.get(at..)?.first_chunk()?))
    }

    fn u32(&self, at: usize) -> Option<u32> {
        Some(self.order.read_u32(*self.bytes.get(at..)?.first_chunk()?))
    }

    /// The directory at `place`, or `None` if it is missing or runs past the end.
    fn table(&self, place: Place) -> Option<Table> {
        let at = match place {
            Place::In(directory) => match directory.pointer() {
                None => self.u32(4)?,
                Some(pointer) => {
                    let entry = self.entry(pointer)?;
                    if !matches!(entry.kind, TYPE_LONG | TYPE_IFD) || entry.count != 1 {
                        return None;
                    }
                    self.order.read_u32(entry.value)
                }
            },
            Place::Thumbnail => self.table(Place::In(ExifDirectory::Image))?.next,
        };
        let at = at as usize;
        if at < HEADER {
            return None;
        }

        let count = usize::from(self.u16(at)?);
        let end = at + 2 + count * Entry::SIZE;
        let entries = self.bytes.get(at + 2..end)?.as_chunks::<{ Entry::SIZE }>().0;
        let entries = entries.iter().map(|raw| Entry::from_bytes(raw, self.order)).collect();
        // Some writers leave out the link to the next directory when there is none.
        let next = self.u32(end);
        Some(Table {
            range: at..end + if next.is_some() { 4 } else { 0 },
            entries,
            next: next.unwrap_or(0),
        })
    }

    /// The numbers of the tags in a directory, in the order they are stored.
    #[cfg(test)]
    pub(super) fn tag_ids(&self, directory: ExifDirectory) -> Vec<u16> {
        let table = self.table(Place::In(directory)).unwrap_or_default();
        table.entries.iter().map(|entry| entry.tag).collect()
    }

    fn entry(&self, tag: ExifTag) -> Option<Entry> {
        let table = self.table(Place::In(tag.directory))?;
        table.entries.into_iter().find(|entry| entry.tag == tag.id)
    }

    /// Where the value of `entry` is, if that is not in the entry itself. One that runs past the end is `None`.
    fn value_range(&self, entry: &Entry) -> Option<Range<usize>> {
        let start = self.order.read_u32(entry.value) as usize;
        let Some((size, _)) = type_sizes(entry.kind) else {
            // There is no telling how long it is, or if it is elsewhere at all, so allow for the most it can be.
            let end = start.saturating_add((entry.count as usize).saturating_mul(8));
            let end = end.min(self.bytes.len());
            return (HEADER <= start && start < end).then_some(start..end);
        };
        let size = (entry.count as usize).checked_mul(size)?;
        let end = start.checked_add(size)?;
        (size > 4 && HEADER <= start && end <= self.bytes.len()).then_some(start..end)
    }

    fn data<'a>(&'a self, entry: &'a Entry) -> Option<&'a [u8]> {
        let size = (entry.count as usize).checked_mul(type_sizes(entry.kind)?.0)?;
        match entry.value.get(..size) {
            Some(inline) => Some(inline),
            None => self.value_range(entry).map(|range| &self.bytes[range]),
        }
    }

    /// The value of `entry` as whole numbers, or none if it is something else.
    fn numbers(&self, entry: &Entry) -> Vec<u32> {
        let data = self.data(entry).unwrap_or_default();
        match entry.kind {
            TYPE_BYTE => data.iter().map(|&byte| byte.into()).collect(),
            TYPE_SHORT => {
                let chunks = data.as_chunks().0.iter();
                chunks.map(|&bytes| self.order.read_u16(bytes).into()).collect()
            }
            TYPE_LONG => {
                let chunks = data.as_chunks().0.iter();
                chunks.map(|&bytes| self.order.read_u32(bytes)).collect()
            }
            _ => Vec::new(),
        }
    }

    // ── Freeing ───────────────────────────────────────────────────────────────────────────────────────────────

    /// Everything in the block that is accounted for, and what it belongs to.
    fn extents(&self) -> Vec<(Owner, Range<usize>)> {
        let mut extents = Vec::new();
        for place in Place::ALL {
            let Some(table) = self.table(place) else { continue };
            for entry in &table.entries {
                extents.extend(
                    self.value_range(entry)
                        .map(|range| (Owner::Value(place, entry.tag), range)),
                );
            }
            extents.push((Owner::Table(place), table.range));
        }
        extents
    }

    fn is_shared(&self, range: &Range<usize>, place: Place, tag: u16) -> bool {
        self.extents().into_iter().any(|(owner, other)| {
            owner != Owner::Value(place, tag) && other.start < range.end && range.start < other.end
        })
    }

    /// Frees whole directories, all their values, and `data` besides.
    fn erase(&mut self, places: &[Place], data: Vec<Range<usize>>) {
        let gone = |owner| match owner {
            Owner::Table(place) | Owner::Value(place, _) => places.contains(&place),
        };
        let extents = self.extents().into_iter().filter(|(owner, _)| gone(*owner));
        let ranges = extents.map(|(_, range)| range).chain(data).collect();
        self.free(ranges, gone);
    }

    /// Overwrites `ranges` with zeros, and cuts them off where they are the end of the block. What anything but `gone`
    /// uses is left alone, as damaged blocks can have values on top of each other.
    fn free(&mut self, ranges: Vec<Range<usize>>, gone: impl Fn(Owner) -> bool) {
        let kept = self.extents().into_iter().filter(|(owner, _)| !gone(*owner));
        let kept = merged(kept.map(|(_, range)| range).collect());

        // From the end, so that one cut can bring the next one to the end.
        for range in merged(ranges).into_iter().rev() {
            let mut end = range.end;
            let below = kept.partition_point(|kept| kept.start < range.end);
            for used in kept[..below].iter().rev().take_while(|used| used.end > range.start) {
                self.blank(used.end.min(end)..end);
                end = used.start.max(range.start);
            }
            self.blank(range.start..end);
        }
    }

    fn blank(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.bytes[range.clone()].fill(0);
        // There may be one more byte, to make the length even.
        if matches!(self.bytes[range.end..], [] | [0]) {
            self.bytes.truncate(range.start);
        }
    }
}

/// Sorts `ranges` and joins those that touch.
fn merged(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn invalid(reason: &str) -> ImageError {
    ImageError::InvalidMetadata {
        kind: MetadataKind::Exif,
        reason: reason.into(),
    }
}

/// A directory in the block. The thumbnail has one too, which nothing outside this module gets to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    In(ExifDirectory),
    Thumbnail,
}

impl Place {
    const ALL: [Place; 5] = [
        Place::In(ExifDirectory::Image),
        Place::In(ExifDirectory::Photo),
        Place::In(ExifDirectory::Gps),
        Place::In(ExifDirectory::Interop),
        Place::Thumbnail,
    ];
}

/// What a part of the block belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Table(Place),
    Value(Place, u16),
}

#[derive(Debug, Default)]
struct Table {
    range: Range<usize>,
    entries: Vec<Entry>,
    /// Where the directory after this one is, or 0. Only the first has one: the thumbnail's.
    next: u32,
}

impl Table {
    fn to_bytes(&self, order: ByteOrder) -> Vec<u8> {
        let mut bytes = order.u16(self.entries.len() as u16).to_vec();
        bytes.extend(self.entries.iter().flat_map(|entry| entry.to_bytes(order)));
        bytes.extend(order.u32(self.next));
        bytes
    }
}

#[derive(Debug)]
struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    /// The value if it is at most four bytes long, and otherwise where it is.
    value: [u8; 4],
}

impl Entry {
    const SIZE: usize = 12;

    fn from_bytes(&[a, b, c, d, e, f, g, h, ref value @ ..]: &[u8; Self::SIZE], order: ByteOrder) -> Self {
        Self {
            tag: order.read_u16([a, b]),
            kind: order.read_u16([c, d]),
            count: order.read_u32([e, f, g, h]),
            value: *value,
        }
    }

    fn to_bytes(&self, order: ByteOrder) -> [u8; Self::SIZE] {
        let ([a, b], [c, d], [e, f, g, h]) = (order.u16(self.tag), order.u16(self.kind), order.u32(self.count));
        let [i, j, k, l] = self.value;
        [a, b, c, d, e, f, g, h, i, j, k, l]
    }
}

// ── Orientation ───────────────────────────────────────────────────────────────────────────────────────────────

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

/// Updates `block` for a picture that `orientation` has been applied to: its orientation is reset, its recorded size is
/// exchanged if the sides were, and its thumbnail, which was not turned, is removed. A block that cannot be read is
/// returned as it is.
///
/// `stored` is the size before the turn, where it is known. A recorded size that is something else is left alone, as
/// some software writes the size after the turn.
pub(super) fn turn_upright(mut block: Vec<u8>, orientation: Orientation, stored: Option<(u32, u32)>) -> Vec<u8> {
    // An unusual type for the tag is skipped by the reader above, and by this as well.
    let _ = Orientation::remove_from_exif_chunk(&mut block);
    if orientation == Orientation::NoTransforms {
        return block;
    }
    let Ok(mut exif) = Exif::parse(block.as_slice()) else {
        return block;
    };

    if swaps_sides(orientation) {
        for (width, height) in [
            (ExifTag::PIXEL_WIDTH, ExifTag::PIXEL_HEIGHT),
            (ExifTag::IMAGE_WIDTH, ExifTag::IMAGE_HEIGHT),
        ] {
            if let (Some(w), Some(h)) = (exif.number(width), exif.number(height))
                && stored.is_none_or(|stored| stored == (w, h))
            {
                // Both tags are there, so there is nothing to add and this cannot fail.
                let _ = exif.set_number(width, h).and_then(|()| exif.set_number(height, w));
            }
        }
    }
    exif.remove_thumbnail();
    exif.into()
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
            &entry(ExifTag::PIXEL_WIDTH.id, 3, short(width)),
            &entry(ExifTag::PIXEL_HEIGHT.id, 4, u32(height)),
            &u32(0),
            &[0; 6],
        ]
        .concat()
    }

    fn size(exif: &[u8]) -> (u32, u32) {
        let exif = Exif::parse(exif).unwrap();
        let value = |tag| exif.number(tag).unwrap();
        (value(ExifTag::PIXEL_WIDTH), value(ExifTag::PIXEL_HEIGHT))
    }

    #[test]
    fn a_turn_updates_the_size_and_removes_the_thumbnail() {
        for big_endian in [false, true] {
            for (value, swapped) in [(1, false), (2, false), (3, false), (5, true), (6, true), (8, true)] {
                let exif = block(big_endian, value, 320, 200);
                let found = orientation(&exif);
                let exif = turn_upright(exif, found, Some((320, 200)));

                assert_eq!(orientation(&exif), Orientation::NoTransforms);
                assert_eq!(size(&exif), if swapped { (200, 320) } else { (320, 200) }, "{value}");
                assert_eq!(exif[34..38] == [0; 4], value != 1, "{value}");
                // The empty thumbnail directory was all there was at the end.
                assert_eq!(exif.len(), if value == 1 { 74 } else { 68 });
            }
        }
    }

    #[test]
    fn a_size_that_is_already_right_is_left_alone() {
        let exif = turn_upright(block(false, 6, 200, 320), Orientation::Rotate90, Some((320, 200)));
        assert_eq!(size(&exif), (200, 320));
    }

    #[test]
    fn damaged_blocks_never_panic() {
        let whole = block(false, 6, 320, 200);
        for length in 0..whole.len() {
            turn_upright(whole[..length].to_vec(), Orientation::Rotate90, None);
        }
        for at in 0..whole.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                turn_upright(damaged, Orientation::Rotate90, None);
            }
        }
    }
}

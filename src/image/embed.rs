//! Writes the metadata the `image` crate's encoders have no way to accept: XMP in JPEG, PNG and GIF, and the color
//! profile in GIF and BMP (which it cannot read back from BMP either).

use std::io::{self, Read, Seek, SeekFrom, Write};

/// The identifier in front of an XMP packet in a JPEG `APP1` segment.
pub(super) const JPEG_XMP_NAMESPACE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

// ── JPEG and PNG ──────────────────────────────────────────────────────────────────────────────────────────────

/// Passes everything through to `inner`, adding `insert` once `at` bytes have gone by. This is what lets a segment be
/// added to an encoder's output without buffering it.
pub(super) struct InsertAt<'a, W> {
    inner: W,
    at: usize,
    insert: Option<&'a [u8]>,
}

impl<'a, W: Write> InsertAt<'a, W> {
    /// `insert` may be `None`, which changes nothing about the output.
    pub(super) fn new(inner: W, at: usize, insert: Option<&'a [u8]>) -> Self {
        Self { inner, at, insert }
    }
}

impl<W: Write> Write for InsertAt<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.insert.is_none() || buf.is_empty() {
            return self.inner.write(buf);
        }
        if self.at == 0 {
            if let Some(insert) = self.insert.take() {
                self.inner.write_all(insert)?;
            }
            return self.inner.write(buf);
        }

        let written = self.inner.write(&buf[..buf.len().min(self.at)])?;
        self.at -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Where the XMP segment goes in a JPEG from the `image` crate: past the start marker (2 bytes) and the JFIF segment
/// (18), which must come first, and past the EXIF segment (10 more than its block), which readers expect next.
pub(super) fn jpeg_xmp_position(exif: Option<&[u8]>) -> usize {
    20 + exif.map_or(0, |exif| exif.len() + 10)
}

/// The `APP1` segment holding `xmp`, whose size has been checked to fit.
pub(super) fn jpeg_xmp_segment(xmp: &[u8]) -> Vec<u8> {
    let length = (2 + JPEG_XMP_NAMESPACE.len() + xmp.len()) as u16;
    let mut segment = vec![0xFF, 0xE1];
    segment.extend(length.to_be_bytes());
    segment.extend(JPEG_XMP_NAMESPACE);
    segment.extend(xmp);
    segment
}

/// Where the XMP chunk goes in a PNG: past the signature (8 bytes) and `IHDR` (25), which must come first.
pub(super) const PNG_XMP_POSITION: usize = 33;

/// The uncompressed `iTXt` chunk holding `xmp`.
pub(super) fn png_xmp_chunk(xmp: &[u8]) -> Vec<u8> {
    // After the keyword: not compressed, compression method 0, and an empty language tag and translated keyword.
    const HEADER: &[u8] = b"iTXtXML:com.adobe.xmp\0\0\0\0\0";

    let mut chunk = ((HEADER.len() - 4 + xmp.len()) as u32).to_be_bytes().to_vec();
    chunk.extend(HEADER);
    chunk.extend(xmp);
    let crc = crc32(&chunk[4..]);
    chunk.extend(crc.to_be_bytes());
    chunk
}

/// The CRC-32 PNG ends each chunk with. Bit by bit, because all it ever covers is one XMP packet.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

// ── GIF ───────────────────────────────────────────────────────────────────────────────────────────────────────

/// Adds the profile and the XMP packet to an encoded GIF, as application extensions ahead of the first frame.
pub(super) fn embed_in_gif(gif: &mut Vec<u8>, icc: Option<&[u8]>, xmp: Option<&[u8]>) {
    let mut extensions = Vec::new();
    if let Some(icc) = icc {
        extensions.extend(b"\x21\xFF\x0BICCRGBG1012");
        for block in icc.chunks(255) {
            extensions.push(block.len() as u8);
            extensions.extend(block);
        }
        extensions.push(0);
    }
    if let Some(xmp) = xmp {
        // The packet is not split into blocks. The descending run after it is what brings a reader that takes the text
        // for block lengths to the terminator, wherever in the run it lands.
        extensions.extend(b"\x21\xFF\x0BXMP DataXMP");
        extensions.extend(xmp);
        extensions.push(1);
        extensions.extend((0..=255_u8).rev());
        extensions.push(0);
    }

    // The header and screen descriptor take 13 bytes; the color table that may follow holds 3 bytes per color.
    let flags = gif[10];
    let color_table = if flags & 0x80 == 0 { 0 } else { 3 << ((flags & 7) + 1) };
    let position = 13 + color_table;
    gif.splice(position..position, extensions);
}

// ── BMP ───────────────────────────────────────────────────────────────────────────────────────────────────────

/// The size of the file header every BMP starts with; the `BITMAPV5HEADER` offsets below are counted from its end.
const BMP_FILE_HEADER: usize = 14;
/// The size of `BITMAPV5HEADER`, the only header with room for a profile.
const BMP_V5_HEADER: usize = 124;
const BMP_COLOR_SPACE: usize = 56;
const BMP_INTENT: usize = 108;
const BMP_PROFILE_OFFSET: usize = 112;
const BMP_PROFILE_SIZE: usize = 116;

/// `PROFILE_EMBEDDED`: the color space is the ICC profile inside the file.
const PROFILE_EMBEDDED: u32 = u32::from_be_bytes(*b"MBED");
/// `LCS_GM_IMAGES`: the perceptual intent, which is the one for photographs.
const INTENT_IMAGES: u32 = 4;

/// Adds the profile to an encoded BMP, widening its header to a `BITMAPV5HEADER`.
pub(super) fn embed_in_bmp(bmp: &mut Vec<u8>, icc: &[u8]) -> io::Result<()> {
    let old_header = read_u32_le(bmp, BMP_FILE_HEADER) as usize;
    let grown = BMP_V5_HEADER - old_header;
    let profile_at = bmp.len() + grown;
    let file_size = u32::try_from(profile_at + icc.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the BMP would be larger than 4 GiB"))?;
    let pixels_at = read_u32_le(bmp, 10) + grown as u32;

    // Every newer header starts with the older ones, so the fields already written stay where they are.
    let end = BMP_FILE_HEADER + old_header;
    bmp.splice(end..end, std::iter::repeat_n(0, grown));
    bmp.extend(icc);

    let mut set = |at: usize, value: u32| bmp[at..at + 4].copy_from_slice(&value.to_le_bytes());
    set(2, file_size);
    set(10, pixels_at);
    set(BMP_FILE_HEADER, BMP_V5_HEADER as u32);
    set(BMP_FILE_HEADER + BMP_COLOR_SPACE, PROFILE_EMBEDDED);
    set(BMP_FILE_HEADER + BMP_INTENT, INTENT_IMAGES);
    set(
        BMP_FILE_HEADER + BMP_PROFILE_OFFSET,
        (profile_at - BMP_FILE_HEADER) as u32,
    );
    set(BMP_FILE_HEADER + BMP_PROFILE_SIZE, icc.len() as u32);
    Ok(())
}

/// Reads the profile embedded in a BMP, or `None` when it has none.
pub(super) fn bmp_icc(reader: &mut (impl Read + Seek)) -> io::Result<Option<Vec<u8>>> {
    let mut header = Vec::new();
    reader
        .by_ref()
        .take((BMP_FILE_HEADER + BMP_V5_HEADER) as u64)
        .read_to_end(&mut header)?;
    if header.len() < BMP_FILE_HEADER + BMP_V5_HEADER {
        return Ok(None);
    }

    let field = |at| read_u32_le(&header, BMP_FILE_HEADER + at);
    if (field(0) as usize) < BMP_V5_HEADER || field(BMP_COLOR_SPACE) != PROFILE_EMBEDDED {
        return Ok(None);
    }

    let size = field(BMP_PROFILE_SIZE);
    reader.seek(SeekFrom::Start(
        BMP_FILE_HEADER as u64 + u64::from(field(BMP_PROFILE_OFFSET)),
    ))?;
    let mut icc = Vec::new();
    reader.by_ref().take(u64::from(size)).read_to_end(&mut icc)?;
    Ok((icc.len() == size as usize).then_some(icc))
}

/// # Panics
///
/// If there are not four bytes at `at`; every caller has them.
fn read_u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

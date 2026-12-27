# `image` module

Encode and decode images across **8 formats** behind one small, uniform, synchronous API — plus **camera RAW decoding** behind the optional `image-raw` feature. Decoding always yields a `image::DynamicImage`; encoding takes one.

| Family           | Formats                                   | Backed by                                                                                         |
|------------------|-------------------------------------------|---------------------------------------------------------------------------------------------------|
| Native           | `bmp`, `gif`, `jpg`/`jpeg`, `png`, `tiff`/`tif` | the [`image`](https://crates.io/crates/image) crate                                               |
| Dedicated codecs | `avif`, `heif`/`heic`, `webp`             | the author's `avif-rs` / `heif-rs` / `webp-rs` crates (never the `image` crate's built-in codecs) |
| Camera RAW *(decode only)* | `dng`, `nef`, `cr2`/`cr3`, `arw`, `raf`, `orf`, `rw2` and ~20 more | `zenraw` on its `rawler` backend — behind the separate `image-raw` feature. See [RAW decoding](#raw-decoding-image-raw) |

## Enabling

Gated behind the `image` Cargo feature:

```toml
[dependencies]
rust-sak = { version = "2", features = ["image"] }
# you'll also want the `image` crate for `DynamicImage`:
image = { version = "0.25", default-features = false }
```

```rust
use rust_sak::image::{
    decode_file, decode_bytes, decode_bytes_with_format, format_from_bytes,
    probe_file, probe_bytes,
    read_metadata_file, read_metadata_bytes, read_gain_map_file, read_gain_map_bytes,
    encode_file, encode_writer, encode_file_with_metadata, encode_writer_with_metadata,
    encode_file_with_gain_map, encode_writer_with_gain_map,
    ImageFormat, ImageInfo, Metadata, MetadataKind, Exif, ExifDirectory, ExifTag, GainMap, Cicp, Hdr, EncodeOptions, PngCompression, PngFilter, Preset, Chroma,
    ImageError, Result,
};
```

> **Build note:** the `avif`/`heif`/`webp` crates download prebuilt **static** codec binaries on first build (internet required, or point `AVIF_BINARIES_DIR` / `HEIF_BINARIES_DIR` / `WEBP_BINARIES_DIR` at pre-extracted archives). No system libraries are needed at runtime. The AVIF (SVT-AV1) encoder keeps per-encode global state, so this module serializes AVIF encodes against each other internally: encoding several AVIFs concurrently is **safe**, but they are processed one at a time rather than in parallel. It still hangs on sub-16px frames.

## Public functions

All are synchronous. Every one that touches a file or a codec returns `Result<T, ImageError>`; `rotate`, `transform`
and `fit` are pure pixel arithmetic with nothing to fail, so they return their picture directly.

### Decoding → `DynamicImage`

| Function                   | Signature                                                                                | What it does                                                                                                    |
|----------------------------|------------------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------|
| `decode_file`              | `fn decode_file(path: impl AsRef<Path>) -> Result<DynamicImage>`                         | Reads and decodes a file; format chosen from the **extension**. `UnknownExtension` if unrecognized.             |
| `decode_bytes`             | `fn decode_bytes(bytes: &[u8]) -> Result<DynamicImage>`                                  | Decodes in-memory bytes; format guessed from the **magic bytes**. `UnrecognizedFormat` if no signature matches. |
| `decode_bytes_with_format` | `fn decode_bytes_with_format(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage>` | Decodes in-memory bytes with an **explicit** format (no guessing).                                              |

### Detecting & probing (no decode)

| Function            | Signature                                                    | What it does                                                                                                              |
|---------------------|--------------------------------------------------------------|---------------------------------------------------------------------------------------------------------------------------|
| `format_from_bytes` | `fn format_from_bytes(bytes: &[u8]) -> Result<ImageFormat>`  | Sniffs the format from magic bytes **without decoding pixels**. `UnrecognizedFormat` if no match.                         |
| `probe_bytes`       | `fn probe_bytes(bytes: &[u8]) -> Result<ImageInfo>`          | Reads metadata (dimensions, color type, bit depth, color profile) from the header; format guessed from **magic bytes**. No pixel decode. |
| `probe_file`        | `fn probe_file(path: impl AsRef<Path>) -> Result<ImageInfo>` | Same, for a file; format from the **extension**. Reads the file bytes but never decodes pixels.                           |

Every decode returns the picture **upright**: an orientation recorded in the file is applied to the pixels, and the probes report the size that results.

> **Changed after 26.12.0:** AVIF and WebP used to be the exceptions, decoded and probed as stored. A file of either format that records an orientation now comes back turned.

### Reading metadata (no decode)

| Function              | Signature                                                           | What it does                                                                     |
|-----------------------|---------------------------------------------------------------------|----------------------------------------------------------------------------------|
| `read_metadata_file`  | `fn read_metadata_file(path: impl AsRef<Path>) -> Result<Metadata>` | Reads the EXIF, ICC, XMP and IPTC blocks; format from the **extension**.               |
| `read_metadata_bytes` | `fn read_metadata_bytes(bytes: &[u8]) -> Result<Metadata>`          | Same, for in-memory bytes; format guessed from the **magic bytes**.              |

See [Metadata](#metadata-exif-icc-xmp-iptc) for what comes back and how to write it.

### Reading a gain map

| Function              | Signature                                                                  | What it does                                                                                              |
|-----------------------|----------------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------|
| `read_gain_map_file`  | `fn read_gain_map_file(path: impl AsRef<Path>) -> Result<Option<GainMap>>` | Reads and decodes the HDR gain map, if there is one, but not the picture; format from the **extension**.  |
| `read_gain_map_bytes` | `fn read_gain_map_bytes(bytes: &[u8]) -> Result<Option<GainMap>>`          | Same, for in-memory bytes; format guessed from the **magic bytes**.                                       |

See [HDR gain maps](#hdr-gain-maps).

### Transforming

| Function | Signature                                                      | What it does                                                                                                                     |
|----------|------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------|
| `rotate` | `fn rotate(image: &DynamicImage, degrees: f64) -> DynamicImage` | Turns an image by **any** angle onto a canvas expanded to contain it. **Positive is clockwise.** The result **carries alpha**. |
| `fit`    | `fn fit(img: &DynamicImage, bound: NonZeroU32) -> Cow<'_, DynamicImage>` | Scales an image down so its **longer edge equals `bound`**, keeping the aspect ratio. **Never enlarges.** |
| `transform` | `fn transform(image: &DynamicImage, matrix: [[f64; 2]; 2]) -> DynamicImage` | Maps an image through **any 2x2 linear map** about its centre (turn, mirror, scale, and their products) onto a canvas expanded to contain it. The result **carries alpha**. |

The `image` crate already flips (`imageops::flip_horizontal`, `flip_vertical`), turns by quarter turns
(`rotate90`/`180`/`270`) and crops (`crop_imm`), and this module does not wrap any of them — `rotate`, `transform`
and `fit` are the pieces that were missing.

- **Positive is clockwise**, matching CSS `transform: rotate()` and the direction an on-screen rotation control
  reports, so no caller has to negate. Angles are taken modulo 360.
- **The canvas grows to the rotated bounding box**, `ceil(w·|cos t| + h·|sin t|)` by `ceil(w·|sin t| + h·|cos t|)`,
  with the source's centre on the destination's centre.
- **The result carries alpha**, because a turn produces pixels no source pixel covers and an opaque type cannot
  represent them: `Rgb8` → `Rgba8`, `Rgb16` → `Rgba16`, `Luma8` → `LumaA8`, `Rgb32F` → `Rgba32F`; an input that
  already has alpha keeps its own type. **Bit depth is preserved** — a 16-bit picture stays 16-bit.
- **The uncovered area is fully transparent.** There is no fill-colour parameter.
- **Sampling is bilinear**, weighted by each neighbour's own alpha so a transparent one cannot bleed its colour
  into the edge. The exact quarter turns take the `image` crate's own exact rotations instead, so they neither
  interpolate nor gain a row.

`transform` is `rotate` generalised to a 2x2 matrix, with the same sampler, alpha rule and depth rule:

- **`[[a, b], [c, d]]` takes the offset `(x, y)` from the source's centre to `(a·x + b·y, c·x + d·y)` from the
  destination's centre**, with y pointing down. A clockwise turn by `t` is `[[cos t, -sin t], [sin t, cos t]]`, a
  mirror left to right is `[[-1, 0], [0, 1]]`, and a product applies right to left: `turn · mirror` mirrors along the
  picture's own axis, then turns it.
- **The canvas is the bounding box**, `ceil(w·|a| + h·|b|)` by `ceil(w·|c| + h·|d|)`, and **at least 1x1** for a
  non-empty source: an axis scaled to zero answers a line one pixel thick, both answer the centre pixel. That is
  what a preview animating a mirror through zero needs at its midpoint.
- **A mirror is exact**: a flip lands every sample on a source pixel, so it equals `imageops::flip_*`.
- **The canvas is as large as the map makes it**: bounding the scale is the caller's business.
- **`rotate` is `transform` with a turn**, except at the exact quarter turns, which `rotate` keeps on the `image`
  crate's exact rotations.

`fit` is the downscale a thumbnail or preview wants:

- **A picture that already fits comes back `Cow::Borrowed`** — no copy and no filter pass.
- **Otherwise it is resampled with Lanczos3.** When the bound is less than a third of the longer edge, a fast
  integer-averaging prefilter (`DynamicImage::thumbnail`) first brings it to three times the bound. The result stays
  above 40 dB PSNR against a pure Lanczos3 pass, for about a third of the cost.
- **The short edge is rounded to the nearest pixel, and is at least 1**, so a 1×10000 strip keeps its column.
- **The colour type is preserved** — RGBA stays RGBA, 16-bit stays 16-bit.

### Encoding

| Function        | Signature                                                                                                                            | What it does                                                        |
|-----------------|--------------------------------------------------------------------------------------------------------------------------------------|---------------------------------------------------------------------|
| `encode_file`   | `fn encode_file(image: &DynamicImage, path: impl AsRef<Path>, options: Option<EncodeOptions>) -> Result<()>`                         | Encodes and writes to `path`; format chosen from the **extension**. |
| `encode_writer` | `fn encode_writer(image: &DynamicImage, writer: &mut impl Write, format: ImageFormat, options: Option<EncodeOptions>) -> Result<()>` | Encodes to any `Write` sink with an **explicit** format.            |
| `encode_file_with_metadata` | `fn encode_file_with_metadata(image: &DynamicImage, path: impl AsRef<Path>, options: Option<EncodeOptions>, metadata: &Metadata) -> Result<()>` | `encode_file`, with metadata written into the file. |
| `encode_writer_with_metadata` | `fn encode_writer_with_metadata(image: &DynamicImage, writer: &mut impl Write, format: ImageFormat, options: Option<EncodeOptions>, metadata: &Metadata) -> Result<()>` | `encode_writer`, with metadata written into the image. |
| `encode_file_with_gain_map` | `fn encode_file_with_gain_map(image: &DynamicImage, path: impl AsRef<Path>, options: Option<EncodeOptions>, metadata: &Metadata, gain_map: &GainMap) -> Result<()>` | `encode_file_with_metadata`, with an HDR gain map beside the image. |
| `encode_writer_with_gain_map` | `fn encode_writer_with_gain_map(image: &DynamicImage, writer: &mut impl Write, format: ImageFormat, options: Option<EncodeOptions>, metadata: &Metadata, gain_map: &GainMap) -> Result<()>` | `encode_writer_with_metadata`, with an HDR gain map beside the image. |

For every encoder, pass `options: None` to use the format's defaults. A `Some(_)` whose variant targets a **different** format than the destination yields `ImageError::FormatMismatch`.

#### Every format writes every picture

Each codec natively accepts only some of `DynamicImage`'s ten colour types — GIF takes 8-bit colour and nothing else, libwebp is 8-bit throughout, TIFF has no grayscale-with-alpha at any depth. **You never have to care.** Before a picture reaches a codec it is converted to the colour type that codec accepts, so **every format encodes every picture**; there is no colour type that makes an encode fail.

The conversion loses as little as the destination forces:

- **Depth** comes down only where the encoder cannot hold it. `png`, `tiff`, `avif` and `heif` keep **16 bits per channel**; `bmp`, `gif`, `jpeg` and `webp` are **8-bit**, so a 16-bit picture is narrowed for those four. A 32-float picture written as PNG becomes 16-bit, not 8-bit.
- **Transparency** is kept wherever the format has an alpha channel, and dropped only where it does not (`jpeg`).
- **Grayscale** is expanded to colour only where the format has no grayscale representation (`gif`).

A picture the target already accepts is **not** converted — it is handed to the codec as it stands, so a lossless format writes it byte for byte. This matters most for RAW, which always develops to 16-bit: a `.nef` exported as PNG or TIFF keeps its depth, and the same file exported as WebP or JPEG comes back 8-bit.

## Metadata (EXIF, ICC, XMP, IPTC)

A `DynamicImage` is only pixels, so `decode_*` and `encode_*` on their own lose the capture date, the GPS position and the color profile. Read them separately and pass them on:

```rust,no_run
use rust_sak::image::{decode_file, encode_file_with_metadata, read_metadata_file};

let image = decode_file("photo.heic")?;
let metadata = read_metadata_file("photo.heic")?;
encode_file_with_metadata(&image, "photo.jpg", None, &metadata)?;
# Ok::<(), rust_sak::image::ImageError>(())
```

`Metadata` holds the raw bytes of each kind as a public `Option<Vec<u8>>`, and can be built from nothing with `with_exif`, `with_icc`, `with_xmp` and `with_iptc`. They are carried as they are. To read or change what the EXIF says, see [Editing EXIF](#editing-exif).

| Kind | BMP | GIF | JPEG | PNG | TIFF | AVIF | HEIF | WebP |
|------|-----|-----|------|-----|------|------|------|------|
| EXIF | –   | –   | ✓    | ✓   | ✓    | ✓    | ✓    | ✓    |
| ICC  | ✓   | ✓   | ✓    | ✓   | ✓    | ✓    | ✓    | ✓    |
| XMP  | –   | ✓   | ✓    | ✓   | ✓    | ✓    | ✓    | ✓    |
| IPTC | –   | –   | ✓    | –   | ✓    | –    | –    | –    |

**Nothing is dropped silently.** Writing a kind the format cannot store is `ImageError::UnsupportedMetadata`. To accept the loss, say so with `metadata.retain_supported(format)`; to ask first, use `format.supports_metadata(kind)`.

### Reading

What comes back describes the pixels `decode_*` returns, so the two can be written out together:

- **The EXIF orientation is reset to normal**, because the decode has applied it. Otherwise every viewer would turn the picture a second time. If that did turn the picture, its recorded width and height are exchanged to match, and the thumbnail, which was not turned, is removed. Nothing else in the block moves, so maker notes stay valid. An orientation repeated inside the XMP is left as it is.
- **A profile for other pixels is left out**: a CMYK JPEG decodes to RGB, which its profile does not describe. `ImageInfo::color_profile` still names it.
- **XMP does not mention other images in the file**, such as a gain map: a new file made from the pixels would not have them.
- **IPTC is the records alone**, without the Photoshop resources a JPEG wraps them in. One of those is another thumbnail.
- **EXIF starts at its TIFF header**, without the `Exif\0\0` that JPEG puts in front.

### Writing

Metadata is checked before anything is written, so when it is refused an existing file is untouched. `ImageError::InvalidMetadata` says what is wrong:

- **EXIF** must start with a TIFF header (a leading `Exif\0\0` is accepted). For TIFF its tags must be readable as well.
- **ICC** must fit the pixels as written, which are never converted. That is an RGB profile, except that a grayscale picture takes a grayscale one in PNG (which allows no other), JPEG and TIFF. The other formats store grayscale as color.
- **XMP** must be UTF-8 text for PNG and GIF.
- **IPTC** must start with a record (`0x1C`).
- **JPEG** holds at most 65,527 bytes of EXIF and 65,506 of IPTC. XMP over 65,504 bytes is split in two by moving its largest properties to the extended part, and refused only if that cannot be done.

### Editing EXIF

A new file made from a photo is not quite what the EXIF describes: its size may differ, another program wrote it, and the thumbnail shows the old picture. `Exif` opens a block to put that right:

```rust,no_run
use rust_sak::image::{Exif, ExifTag, read_metadata_file};

let mut metadata = read_metadata_file("photo.jpg")?;
if let Some(block) = metadata.exif.take() {
    let mut exif = Exif::parse(block)?;
    println!("taken with {:?}", exif.text(ExifTag::MODEL));

    exif.set_text(ExifTag::SOFTWARE, "My Editor 2.0")?;
    exif.set_size(8000, 6000)?;
    exif.remove_thumbnail();
    exif.remove_location();
    metadata = metadata.with_exif(exif);
}
# Ok::<(), rust_sak::image::ImageError>(())
```

| Method | What it does |
|--------|--------------|
| `new()`, `parse(block)` | Starts an empty block, or opens one. `InvalidMetadata` if its first directory is unreadable. |
| `text(tag)`, `number(tag)`, `contains(tag)` | Read a tag. `None` for one that is missing or of another type. |
| `set_text(tag, text)`, `set_number(tag, number)` | Set a tag, adding it and its directory if missing. |
| `set_size(width, height)` | Sets the picture's size everywhere it is recorded. |
| `remove(tag)` | Removes a tag. For one that points to a directory, removes all of that. |
| `remove_thumbnail()`, `remove_location()` | Remove the thumbnail, or everything about where the photo was taken. |
| `compact()` | Lays the block out anew, as small as it gets. |
| `as_bytes()`, `Vec::from(exif)` | The finished block. `Metadata::with_exif` takes an `Exif` directly. |

`ExifTag` has constants for the common tags, and `ExifTag::new(directory, id)` names any other.

- **What is kept does not move**, so maker notes stay valid. A change is made in place if it fits and otherwise goes at the end of the block.
- **What is removed is overwritten**, not only unlinked, so a removed location or thumbnail cannot be recovered from the file. The exception is bytes that something else in a damaged block also uses.
- **The location can be elsewhere too**: in the XMP, the IPTC or a maker note. `remove_location` changes only the EXIF.
- **A JPEG holds at most `Exif::MAX_JPEG_LEN` bytes.** Call `compact()` on a block that is over. It has to give up the maker note, which cannot be moved, and the thumbnail.

### Limits

- **TIFF has no EXIF block**: it keeps the same tags among its own. They are collected into a block when reading and merged when writing, so every tag survives but the bytes differ. The thumbnail in the block is dropped, and maker notes that refer to absolute positions (Canon's do) may no longer resolve. A picture's TIFF also always records a resolution, which is read back even if none was given.
- BigTIFF files give ICC and XMP, not EXIF.
- PNG metadata stored after the pixels is not found.
- A BMP with a profile is valid but unusual, and **macOS (Preview, `sips`) does not open one**. Clear `metadata.icc` when a BMP has to open everywhere.
- In AVIF and HEIF the orientation that counts is the container's own, which this module writes to match the EXIF. A file whose EXIF alone records one, as `exiftool` leaves it, is not turned.
- AVIF and HEIF can describe their colors with `nclx` codes instead of a profile. Those are not returned as ICC, and not carried over.
- Metadata can only be written along with the pixels; there is no editing a file in place.

## HDR gain maps

A gain map is a second, usually smaller image that tells a viewer how much brighter each part of the picture gets on an HDR display. It is what makes an Ultra HDR photo from a phone glow, and other viewers show the plain picture. `decode_*` returns only that picture, so read the gain map separately and pass it on:

```rust,no_run
use rust_sak::image::{decode_file, encode_file_with_gain_map, read_gain_map_file, read_metadata_file};

let image = decode_file("photo.jpg")?;
let metadata = read_metadata_file("photo.jpg")?;
if let Some(gain_map) = read_gain_map_file("photo.jpg")? {
    encode_file_with_gain_map(&image, "photo.avif", None, &metadata, &gain_map)?;
}
# Ok::<(), rust_sak::image::ImageError>(())
```

**JPEG, AVIF and HEIF** hold gain maps, and one read from any of them can be written to any other. `ImageFormat::supports_gain_map` tells them from the rest, which have no standard way to store one and give `ImageError::UnsupportedGainMap`. `ImageInfo::hdr` says whether a file has one without decoding anything.

`GainMap` holds the pixels as a `DynamicImage`, the metadata of ISO 21496-1 as raw bytes, and the color space of the HDR rendition where the file gives one.

- **It has to be framed like the picture.** Crop or turn one, and the other needs the same. Resizing only the picture is fine: viewers scale the gain map to fit.
- **It comes back upright**, like the picture from `decode_*`.
- **It is written at the picture's quality, or 90 if that is lower**, because its errors show up as wrong brightness.
- **It was made for the original picture.** After an edit that changes brightness or color it still applies, but no longer exactly.
- **AVIF and HEIF viewers disagree on turned gain maps.** When the EXIF records an orientation, those two get turned pixels and a normal orientation instead.
- A JPEG gets both the ISO 21496-1 metadata and the older Ultra HDR properties, for readers that know only one.
- **A wrong index does not hide it.** A JPEG lists where its gain map is, and programs that edit the metadata often leave that out of date. It is then looked for among the images after the picture.
- The private gain maps of iPhones before iOS 18 are not read.

## RAW decoding (`image-raw`)

Camera RAW is a **ninth family, decode only**, behind its own Cargo feature. A camera writes RAW and software reads it, so there is no encoder here and no `RawFormat` member of `ImageFormat`.

```toml
rust-sak = { version = "2", features = ["image-raw"] }  # implies "image"
```

With the feature on, **`decode_file` and `decode_bytes` open RAW too** — RAW is another arm of the ordinary decode path, not a parallel one, so code that opens whatever a user supplied needs no RAW-versus-native triage of its own:

```rust,ignore
// Works for png, jpeg, webp, avif, heif… and for nef, cr3, dng, arw.
let image = rust_sak::image::decode_file(path)?;
```

The functions below stay as the **narrow** forms, for a caller that wants anything non-RAW refused, and for the RAW-only metadata that `ImageInfo` cannot carry.

| Function          | Signature                                                            | What it does                                                                                            |
|-------------------|----------------------------------------------------------------------|---------------------------------------------------------------------------------------------------------|
| `decode_raw_bytes` | `fn decode_raw_bytes(bytes: &[u8]) -> Result<DynamicImage>`         | Develops RAW bytes into a display-ready picture. `NotRaw` if they are not RAW.                          |
| `decode_raw_file`  | `fn decode_raw_file(path: impl AsRef<Path>) -> Result<DynamicImage>` | Same, for a file. `UnknownExtension` if the path names no RAW format.                                   |
| `probe_raw_bytes`  | `fn probe_raw_bytes(bytes: &[u8]) -> Result<RawImageInfo>`          | Metadata without decoding pixels. Leaves `format` as `None` for the TIFF-based formats — see below.     |
| `probe_raw_file`   | `fn probe_raw_file(path: impl AsRef<Path>) -> Result<RawImageInfo>` | Same, for a file; always names the `format`, from the extension. **Reads the whole file** (see below).  |
| `is_raw_bytes`     | `fn is_raw_bytes(bytes: &[u8]) -> bool`                             | Cheap header check. **A plain TIFF answers `true`** — see below.                                         |

**Decoding always yields `DynamicImage::ImageRgb16`** — 16 bits per channel, sRGB. The decoder runs its full pipeline to get there: black/white-level normalisation, demosaic, white balance, the camera's colour matrix, tone curve and sRGB gamma, then the crop and EXIF orientation the camera recorded. Sixteen bits are kept rather than narrowed to eight because a RAW file exists precisely because the sensor recorded more than eight.

`read_metadata_file` reads EXIF and XMP from RAW too, as long as the container is a TIFF (NEF, CR2, ARW, DNG, PEF and others). The rest (CR3, RAF, ORF, RW2) give `ImageError::RawMetadataUnsupported`. There is never an ICC profile, because the developed picture is sRGB.

### Three things worth knowing

- **The extension is what distinguishes RAW formats, not the content.** Nearly every RAW format is a TIFF container, so a NEF, an ARW, a CR2 and a PEF all open with the same four bytes. `RawFormat::from_magic` therefore resolves only the containers that identify themselves (DNG, CR3, RAF, RW2, ORF) and returns `None` for the rest rather than guessing, and `is_raw_bytes` cannot tell an ordinary `.tiff` photograph from a NEF. **Route on the file extension**, not on content, or a genuine TIFF ends up in the RAW decoder.

  This is why `decode_file` opens every RAW format while `decode_bytes` opens only the self-identifying containers: given a name the answer is unambiguous, given bytes it is not. A native extension always wins, so a `.tiff` is never claimed for RAW. When you have the bytes and know they are RAW, call `decode_raw_bytes` and say so.
- **`probe_raw_file` reads the whole file**, where `probe_file` reads only a header. That is the backend's constraint, not a choice: RAW metadata lives in IFD chains whose offsets routinely point deep into a 40 MB file, so a bounded prefix would miss more often than it hit. Worth knowing if you are listing a directory of RAWs.
- **A camera the backend does not know is a refusal, never a wrong picture.** `rawler` reads 300-plus cameras; one outside that set comes back as `ImageError::Raw` naming the failure.

### Types

| Type           | What it is                                                                                                                            |
|----------------|-----------------------------------------------------------------------------------------------------------------------------------------|
| `RawFormat`    | The decode-only format enum — `Dng`, `Nef`, `Cr2`, `Cr3`, `Arw`, `Raf`, `Orf`, `Rw2` and ~17 more, with `from_extension`/`from_path`/`extension`/`from_magic`. |
| `RawImageInfo` | `format: Option<RawFormat>`, `width`, `height`, `bit_depth: Option<u8>`, `make`, `model`, `is_dng`. Separate from `ImageInfo` because `ImageInfo::format` has no RAW member, and because make and model are what a photographer's file listing wants. |

## Types

### `ImageFormat`

`Bmp` · `Gif` · `Jpeg` · `Png` · `Tiff` · `Avif` · `Heif` · `WebP`. Helpers:

- `ImageFormat::from_extension(&str) -> Option<Self>` — case-insensitive, no leading dot (`jpg`↔`jpeg`, `heif`↔`heic`).
- `ImageFormat::from_path(impl AsRef<Path>) -> Option<Self>`
- `ImageFormat::from_magic(&[u8]) -> Option<Self>` — signature sniff (incl. ISO-BMFF `ftyp` brand to tell avif from heif).
- `ImageFormat::ALL: [ImageFormat; 8]` — every format, in declaration order.
- `ImageFormat::extension(self) -> &'static str` — canonical lowercase extension.
- `ImageFormat::extensions(self) -> &'static [&'static str]` — every lowercase extension that selects the format, canonical first (`jpg`, `jpeg` · `tiff`, `tif` · `heif`, `heic`; the others have one).
- `ImageFormat::supports_gain_map(self) -> bool` — whether the format can hold a gain map; see [HDR gain maps](#hdr-gain-maps).
- `ImageFormat::supports_metadata(self, MetadataKind) -> bool` — whether the format can store that kind; see [Metadata](#metadata-exif-icc-xmp-iptc).
- `ImageFormat::name(self) -> &'static str` — the display name: `BMP`, `GIF`, `JPEG`, `PNG`, `TIFF`, `AVIF`, `HEIF` or `WebP`.

### `ImageInfo`

Returned by `probe_file` / `probe_bytes`. A plain struct of header metadata:

```rust,ignore
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub color_type: image::ColorType,  // the `image` crate's enum (channel layout + sample size)
    pub bit_depth: u8,                 // bits per channel (8/10/12/16/…)
    pub color_profile: Option<String>, // the declared color profile's name, e.g. "Display P3"
    pub hdr: Option<Hdr>,              // `GainMap`, `Pq` or `Hlg`; `None` for an ordinary picture
}
```

`width` and `height` are the size the image decodes to, after the orientation the file records: a portrait photograph stored on its side is reported upright.

`bit_depth` carries the true per-channel depth — important for high-bit-depth AVIF/HEIF (10/12-bit), which `color_type` alone cannot tell apart from 16-bit.

`color_profile` names the profile the file declares, read from the header like everything else here:

- **An embedded ICC profile** (JPEG `APP2`, PNG `iCCP`, TIFF tag 34675, GIF `ICCRGBG1012`, a BMP V5 header, WebP `ICCP`, AVIF/HEIF `colr` of type `prof`/`rICC`) gives the profile's own description, as its author wrote it — `Display P3`, `sRGB IEC61966-2.1` — trimmed and capped at 64 characters.
- **A coded color description** (AVIF/HEIF `colr` of type `nclx`, with no ICC profile beside it) is named from a fixed table: `sRGB` (BT.709 primaries, sRGB transfer), `Display P3` (P3-D65, sRGB transfer), `Rec. 2020` (BT.2020, an SDR transfer), `Rec. 2100 PQ` and `Rec. 2100 HLG`.
- **Otherwise `None`:** no profile, an `nclx` combination outside the table, or an ICC profile with no readable description. Nothing is guessed.

For AVIF, HEIF and WebP the profile is read from the container's boxes and chunks, since the codecs would need the whole file for it. A profile that lies past the 64 KiB prefix `probe_file` starts with makes it re-read the file whole, as a header that does not fit already did.

> **Changed after 26.12.0:** `ImageInfo` gained the public `hdr` field. Code that builds an `ImageInfo` with a struct literal must add it.

> **Changed in 26.10.2:** `ImageInfo` gained the public `color_profile` field and is no longer `Copy` (it is still `Clone`). Code that builds an `ImageInfo` with a struct literal must add the field, and code that copied one implicitly must `.clone()` it.

### `EncodeOptions`

One variant per format — **the variant doubles as the format selector**. Build it directly, or use `EncodeOptions::default_for(format)`; `.format()` returns the `ImageFormat` it targets.

| Variant                | Tunables (with defaults)                                                                                                             |
|------------------------|--------------------------------------------------------------------------------------------------------------------------------------|
| `Bmp` / `Gif` / `Tiff` | none                                                                                                                                 |
| `Jpeg`                 | `quality: u8` (1–100, default 75)                                                                                                    |
| `Png`                  | `compression: PngCompression`, `filter: PngFilter`                                                                                   |
| `Avif`                 | `quality: u8` (0–100, default 60), `speed: u8` (0–10, default 6), `threads: Option<u32>` (default auto)                              |
| `Heif`                 | `quality: u8` (0–100, default 50), `preset: Preset` (default `Medium`), `chroma: Chroma` (default `Yuv420`)                          |
| `WebP`                 | `quality: u8` (default 75), `quality_alpha: u8` (default 100), `compression: u8` (0–6, default 4), `lossless: bool`, `threads: bool` |

Supporting enums:

- `PngCompression` — `Fast` / `Default` *(default)* / `Best`.
- `PngFilter` — `NoFilter` / `Sub` / `Up` / `Avg` / `Paeth` / `Adaptive` *(default)*.
- `Preset`, `Chroma` — re-exported from the `heif` crate (HEIF x265 speed preset and chroma subsampling).

### `ImageError` / `Result<T>`

With `image-raw` on, three further variants appear: `Raw(zenraw::RawError)` for a decode or probe that failed, `NotRaw` for bytes that are recognisable and are not RAW, and `RawMetadataUnsupported` for a RAW container whose metadata is not read.

`Result<T>` is an alias for `std::result::Result<T, ImageError>`. `ImageError` variants:

- Codec wrappers: `Image(image::ImageError)`, `Io(std::io::Error)`, `Webp(..)`, `Avif(..)`, `Heif(..)` (each with a `From` impl).
- Dispatch errors: `UnknownExtension`, `UnrecognizedFormat`, `FormatMismatch { expected, options }`.
- Metadata errors: `UnsupportedMetadata { format, kind }`, `InvalidMetadata { kind, reason }`.
- Gain map errors: `UnsupportedGainMap { format }`, `InvalidGainMap { reason }`.

Implements `Display` and `std::error::Error`.

## Usage

```rust
use image::{DynamicImage, RgbaImage};
use rust_sak::image::{
    decode_bytes, encode_writer, encode_file, format_from_bytes, ImageFormat, EncodeOptions,
};

// Round-trip a tiny image through PNG (a native codec — no extra binaries needed).
let original = DynamicImage::ImageRgba8(RgbaImage::new(2, 2));

let mut bytes = Vec::new();
encode_writer(&original, &mut bytes, ImageFormat::Png, None).unwrap();

assert_eq!(format_from_bytes(&bytes).unwrap(), ImageFormat::Png);

let decoded = decode_bytes(&bytes).unwrap();
assert_eq!((decoded.width(), decoded.height()), (2, 2));

// Encode to a file with custom options (format taken from the ".jpg" extension).
let out = std::env::temp_dir().join("out.jpg");
encode_file(&original, &out, Some(EncodeOptions::Jpeg { quality: 90 })).unwrap();
```

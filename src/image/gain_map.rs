use ::image::metadata::Orientation;
use ::image::{DynamicImage, GenericImageView};

use super::ImageFormat;
use super::error::{ImageError, Result};
use super::{icc, xmp};

/// An HDR gain map: a second, usually smaller image that tells a viewer how much brighter each part of the picture gets
/// on an HDR display. A viewer without one shows the picture itself.
///
/// Read it with [`read_gain_map_file`](super::read_gain_map_file) or
/// [`read_gain_map_bytes`](super::read_gain_map_bytes), and write it with
/// [`encode_file_with_gain_map`](super::encode_file_with_gain_map) or
/// [`encode_writer_with_gain_map`](super::encode_writer_with_gain_map).
///
/// It covers the same scene as its picture. Whatever moves the content of one, such as a crop or a turn, has to be done
/// to the other; resizing the picture alone is fine.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct GainMap {
    /// The gain map's own pixels: grayscale when one gain applies to all channels, color when each has its own. They are
    /// written with 8 bits per channel and no alpha.
    pub image: DynamicImage,
    /// How to apply it: the binary `GainMapMetadata` of ISO 21496-1, starting at its minimum version.
    pub metadata: Vec<u8>,
    /// The ICC profile of the alternate rendition (the HDR one, unless the picture itself is HDR), if it has one.
    pub alternate_icc: Option<Vec<u8>>,
    /// The color codes of the alternate rendition, if it has any. A JPEG has no place for them.
    pub alternate_cicp: Option<Cicp>,
}

/// A color space described by the codes of ITU-T H.273, as AVIF and HEIF do in an `nclx` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cicp {
    /// Color primaries, e.g. 1 for BT.709, 9 for BT.2020, or 12 for Display P3.
    pub primaries: u16,
    /// Transfer characteristics, e.g. 13 for sRGB, 16 for PQ, or 18 for HLG.
    pub transfer: u16,
    /// Matrix coefficients, e.g. 1 for BT.709 or 9 for BT.2020.
    pub matrix: u16,
    /// Whether samples use the full range of values.
    pub full_range: bool,
}

/// How an image file provides high dynamic range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Hdr {
    /// An ordinary picture with a [`GainMap`] beside it.
    GainMap,
    /// Pixels in the PQ encoding (SMPTE ST 2084).
    Pq,
    /// Pixels in the HLG encoding (ARIB STD-B67).
    Hlg,
}

impl Hdr {
    /// The HDR encoding an H.273 transfer code stands for.
    pub(super) fn from_transfer(transfer: u16) -> Option<Self> {
        match transfer {
            TRANSFER_PQ => Some(Hdr::Pq),
            TRANSFER_HLG => Some(Hdr::Hlg),
            _ => None,
        }
    }
}

const TRANSFER_SRGB: u16 = 13;
const TRANSFER_PQ: u16 = 16;
const TRANSFER_HLG: u16 = 18;

impl ImageFormat {
    /// Whether a file of this format can hold a [`GainMap`].
    ///
    /// JPEG, AVIF and HEIF can. The others have no standard way to store one.
    pub fn supports_gain_map(self) -> bool {
        matches!(self, ImageFormat::Jpeg | ImageFormat::Avif | ImageFormat::Heif)
    }
}

impl GainMap {
    /// A gain map with nothing said about the colors of the alternate rendition.
    pub fn new(image: DynamicImage, metadata: impl Into<Vec<u8>>) -> Self {
        Self {
            image,
            metadata: metadata.into(),
            alternate_icc: None,
            alternate_cicp: None,
        }
    }

    pub(super) fn turned(mut self, orientation: Orientation) -> Self {
        self.image.apply_orientation(orientation);
        self
    }

    /// Checks that this can be written to a `format` file. Called before anything is written.
    pub(super) fn check(&self, format: ImageFormat) -> Result<Parameters> {
        if !format.supports_gain_map() {
            return Err(ImageError::UnsupportedGainMap { format });
        }
        let (width, height) = self.image.dimensions();
        if width == 0 || height == 0 {
            return Err(invalid("it has no pixels"));
        }
        let parameters = Parameters::parse(&self.metadata).map_err(invalid)?;
        // The gains are then for colors that only the codes say what they are.
        if format == ImageFormat::Jpeg
            && !parameters.use_base_color_space
            && self.alternate_cicp.is_some()
            && self.alternate_icc.is_none()
        {
            return Err(invalid(
                "it applies in a color space given by codes, and a JPEG needs an ICC profile for it",
            ));
        }
        Ok(parameters)
    }

    /// What to say about the alternate rendition in a file of its own kind, where a JPEG would say nothing. It is then
    /// in the color space of the picture, whose profile is `base_icc`, apart from its encoding.
    pub(super) fn alternate_color(
        &self,
        parameters: &Parameters,
        base_icc: Option<&[u8]>,
    ) -> (Option<Vec<u8>>, Option<Cicp>) {
        if self.alternate_icc.is_some() || self.alternate_cicp.is_some() {
            return (self.alternate_icc.clone(), self.alternate_cicp);
        }
        let primaries = match base_icc.map(icc::description) {
            None => Some(1),
            Some(None) => None,
            Some(Some(name)) if name.contains("P3") => Some(12),
            Some(Some(name)) if name.contains("2020") || name.contains("2100") => Some(9),
            Some(Some(name)) if name.contains("sRGB") => Some(1),
            Some(Some(_)) => None,
        };
        match primaries {
            Some(primaries) => {
                let cicp = Cicp {
                    primaries,
                    transfer: if parameters.alternate_is_hdr() {
                        TRANSFER_PQ
                    } else {
                        TRANSFER_SRGB
                    },
                    matrix: if primaries == 9 { 9 } else { 6 },
                    full_range: true,
                };
                (None, Some(cicp))
            }
            // A color space the codes may have no number for.
            None => (base_icc.map(<[u8]>::to_vec), None),
        }
    }
}

pub(super) fn invalid(reason: impl Into<String>) -> ImageError {
    ImageError::InvalidGainMap { reason: reason.into() }
}

// ── Metadata ───────────────────────────────────────────────────────────────────────────────────────────────────

const MULTICHANNEL: u8 = 0x80;
const USE_BASE_COLOR_SPACE: u8 = 0x40;
/// Early versions of libultrahdr wrote one denominator for all fractions. The standard reserves the bit.
const COMMON_DENOMINATOR: u8 = 0x08;

/// A numerator and a denominator.
type Fraction = (i64, u32);

/// The contents of a `GainMapMetadata`. The gains and headrooms are base-2 logarithms.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Parameters {
    use_base_color_space: bool,
    base_headroom: Fraction,
    alternate_headroom: Fraction,
    /// The same three times over when there is one gain for all.
    channels: [Channel; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Channel {
    min: Fraction,
    max: Fraction,
    gamma: Fraction,
    base_offset: Fraction,
    alternate_offset: Fraction,
}

fn value((numerator, denominator): Fraction) -> f64 {
    numerator as f64 / f64::from(denominator)
}

impl Parameters {
    /// Reads the binary form.
    pub(super) fn parse(bytes: &[u8]) -> std::result::Result<Self, String> {
        let truncated = || "its metadata is truncated".to_owned();
        let (header, mut rest) = bytes.split_first_chunk::<5>().ok_or_else(truncated)?;
        if header[..2] != [0, 0] {
            return Err("its metadata needs a newer version of ISO 21496-1".into());
        }
        let flags = header[4];

        let mut number = || {
            let (bytes, tail) = rest.split_first_chunk::<4>().ok_or_else(truncated)?;
            rest = tail;
            Ok::<_, String>(u32::from_be_bytes(*bytes))
        };
        let common = if flags & COMMON_DENOMINATOR != 0 {
            Some(number()?)
        } else {
            None
        };
        let mut fraction = |signed: bool| {
            let numerator = number()?;
            let numerator = if signed {
                i64::from(numerator as i32)
            } else {
                i64::from(numerator)
            };
            Ok::<_, String>((numerator, common.map_or_else(&mut number, Ok)?))
        };

        let base_headroom = fraction(false)?;
        let alternate_headroom = fraction(false)?;
        let mut channel = || {
            Ok::<_, String>(Channel {
                min: fraction(true)?,
                max: fraction(true)?,
                gamma: fraction(false)?,
                base_offset: fraction(true)?,
                alternate_offset: fraction(true)?,
            })
        };
        let first = channel()?;
        let channels = if flags & MULTICHANNEL != 0 {
            [first, channel()?, channel()?]
        } else {
            [first; 3]
        };

        Self {
            use_base_color_space: flags & USE_BASE_COLOR_SPACE != 0,
            base_headroom,
            alternate_headroom,
            channels,
        }
        .validated()
    }

    fn validated(self) -> std::result::Result<Self, String> {
        let channels = self
            .channels
            .iter()
            .flat_map(|c| [c.min, c.max, c.gamma, c.base_offset, c.alternate_offset]);
        if channels
            .chain([self.base_headroom, self.alternate_headroom])
            .any(|(_, denominator)| denominator == 0)
        {
            return Err("its metadata divides by zero".into());
        }
        if self
            .channels
            .iter()
            .any(|c| value(c.max) < value(c.min) || c.gamma.0 == 0)
        {
            return Err("its metadata gives an impossible range of gains".into());
        }
        Ok(self)
    }

    /// Writes the binary form, always in the layout of the standard.
    pub(super) fn to_bytes(&self) -> Vec<u8> {
        let single = self.has_one_gain();
        let mut flags = 0;
        if !single {
            flags |= MULTICHANNEL;
        }
        if self.use_base_color_space {
            flags |= USE_BASE_COLOR_SPACE;
        }

        let channels = &self.channels[..if single { 1 } else { 3 }];
        let fractions = [self.base_headroom, self.alternate_headroom].into_iter().chain(
            channels
                .iter()
                .flat_map(|c| [c.min, c.max, c.gamma, c.base_offset, c.alternate_offset]),
        );
        let mut bytes = vec![0, 0, 0, 0, flags];
        for (numerator, denominator) in fractions {
            // Signed or not, it is the low 32 bits.
            bytes.extend((numerator as u32).to_be_bytes());
            bytes.extend(denominator.to_be_bytes());
        }
        bytes
    }

    fn has_one_gain(&self) -> bool {
        self.channels[1..].iter().all(|channel| *channel == self.channels[0])
    }

    fn alternate_is_hdr(&self) -> bool {
        value(self.alternate_headroom) >= value(self.base_headroom)
    }

    /// Reads the `hdrgm` properties that JPEGs had before the standard, and most still have besides.
    pub(super) fn from_xmp(packet: &[u8]) -> Option<Self> {
        let names = [
            "GainMapMin",
            "GainMapMax",
            "Gamma",
            "OffsetSDR",
            "OffsetHDR",
            "HDRCapacityMin",
            "HDRCapacityMax",
            "BaseRenditionIsHDR",
        ];
        let found = xmp::gain_map_properties(packet, &names)?;
        let numbers = |index: usize, default: f64| -> Option<[Fraction; 3]> {
            let Some(values) = &found[index] else {
                return Some([fraction_from(default)?; 3]);
            };
            let values: Vec<_> = values
                .iter()
                .map(|value| fraction_from(value.parse().ok()?))
                .collect::<Option<_>>()?;
            match values[..] {
                [one] => Some([one; 3]),
                [r, g, b] => Some([r, g, b]),
                _ => None,
            }
        };

        let (min, max, gamma) = (numbers(0, 0.0)?, numbers(1, 1.0)?, numbers(2, 1.0)?);
        let (mut base, mut alternate) = (numbers(3, 1.0 / 64.0)?, numbers(4, 1.0 / 64.0)?);
        let (mut base_headroom, mut alternate_headroom) = (numbers(5, 0.0)?[0], numbers(6, 1.0)?[0]);
        let base_is_hdr = found[7].as_ref().and_then(|values| values.first());
        if base_is_hdr.is_some_and(|value| value.eq_ignore_ascii_case("true")) {
            std::mem::swap(&mut base, &mut alternate);
            std::mem::swap(&mut base_headroom, &mut alternate_headroom);
        }

        Self {
            // The properties cannot say otherwise.
            use_base_color_space: true,
            base_headroom,
            alternate_headroom,
            channels: std::array::from_fn(|c| Channel {
                min: min[c],
                max: max[c],
                gamma: gamma[c],
                base_offset: base[c],
                alternate_offset: alternate[c],
            }),
        }
        .validated()
        .ok()
    }

    /// Writes the `hdrgm` properties, for readers from before the standard.
    pub(super) fn to_xmp(&self) -> Vec<u8> {
        let number = |fraction| {
            let text = format!("{:.8}", value(fraction));
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        };
        let property = |name: &str, get: fn(&Channel) -> Fraction| {
            let [r, g, b] = self.channels.each_ref().map(|channel| number(get(channel)));
            if r == g && g == b {
                format!("<hdrgm:{name}>{r}</hdrgm:{name}>")
            } else {
                format!(
                    "<hdrgm:{name}><rdf:Seq><rdf:li>{r}</rdf:li><rdf:li>{g}</rdf:li><rdf:li>{b}</rdf:li></rdf:Seq></hdrgm:{name}>"
                )
            }
        };

        let base: fn(&Channel) -> Fraction = |c| c.base_offset;
        let alternate: fn(&Channel) -> Fraction = |c| c.alternate_offset;
        let (sdr, hdr) = if self.alternate_is_hdr() {
            (base, alternate)
        } else {
            (alternate, base)
        };
        let (low, high) = if self.alternate_is_hdr() {
            (self.base_headroom, self.alternate_headroom)
        } else {
            (self.alternate_headroom, self.base_headroom)
        };

        let properties = [
            property("GainMapMin", |c| c.min),
            property("GainMapMax", |c| c.max),
            property("Gamma", |c| c.gamma),
            property("OffsetSDR", sdr),
            property("OffsetHDR", hdr),
        ]
        .concat();
        xmp::packet(&format!(
            r#"<rdf:Description rdf:about="" xmlns:hdrgm="{}" hdrgm:Version="1.0" hdrgm:BaseRenditionIsHDR="{}" hdrgm:HDRCapacityMin="{}" hdrgm:HDRCapacityMax="{}">{properties}</rdf:Description>"#,
            xmp::HDRGM,
            if self.alternate_is_hdr() { "False" } else { "True" },
            number(low),
            number(high),
        ))
        .into_bytes()
    }
}

/// The fraction for a decimal number, exact as far as eight digits after the point go. `None` if it is out of range.
fn fraction_from(value: f64) -> Option<Fraction> {
    let denominator: u32 = if value.abs() < 20.0 { 100_000_000 } else { 100_000 };
    let numerator = (value * f64::from(denominator)).round();
    if !value.is_finite() || numerator.abs() > f64::from(i32::MAX) {
        return None;
    }
    let numerator = numerator as i64;

    let (mut a, mut b) = (numerator.unsigned_abs(), u64::from(denominator));
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some((numerator / a as i64, (u64::from(denominator) / a) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameters(multichannel: bool, hdr_base: bool) -> Parameters {
        let channel = |max| Channel {
            min: (-1, 2),
            max,
            gamma: (4, 5),
            base_offset: (1, 64),
            alternate_offset: (1, 32),
        };
        let (base_headroom, alternate_headroom) = if hdr_base {
            ((23, 10), (0, 1))
        } else {
            ((0, 1), (23, 10))
        };
        Parameters {
            use_base_color_space: true,
            base_headroom,
            alternate_headroom,
            channels: if multichannel {
                [channel((2, 1)), channel((5, 2)), channel((3, 1))]
            } else {
                [channel((2, 1)); 3]
            },
        }
    }

    #[test]
    fn both_forms_of_the_metadata_roundtrip() {
        for multichannel in [false, true] {
            for hdr_base in [false, true] {
                let parameters = parameters(multichannel, hdr_base);
                let bytes = parameters.to_bytes();
                assert_eq!(bytes.len(), if multichannel { 141 } else { 61 });
                assert_eq!(Parameters::parse(&bytes), Ok(parameters.clone()));
                assert_eq!(Parameters::from_xmp(&parameters.to_xmp()), Some(parameters));
            }
        }
    }

    #[test]
    fn the_layout_with_a_common_denominator_is_read_and_replaced() {
        let mut bytes = vec![0, 0, 0, 0, USE_BASE_COLOR_SPACE | COMMON_DENOMINATOR];
        for number in [10i32, 0, 23, -5, 20, 8, 1, 1] {
            bytes.extend(number.to_be_bytes());
        }
        let parsed = Parameters::parse(&bytes).unwrap();
        assert_eq!(parsed.channels[2].min, (-5, 10));
        assert_eq!(Parameters::parse(&parsed.to_bytes()), Ok(parsed));
    }

    #[test]
    fn impossible_metadata_is_refused() {
        let good = parameters(false, false).to_bytes();
        for length in 0..good.len() {
            assert!(Parameters::parse(&good[..length]).is_err(), "{length}");
        }
        for at in [1, 9, 17, 25, 33, 41, 49, 57] {
            let mut bad = good.clone();
            if at == 1 {
                bad[1] = 1
            } else {
                bad[at..at + 4].fill(0)
            }
            assert!(Parameters::parse(&bad).is_err(), "{at}");
        }
    }
}

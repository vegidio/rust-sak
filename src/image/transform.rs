use ::image::{DynamicImage, ImageBuffer, Pixel, Primitive};

/// Maps an image through a 2x2 linear map about its centre, onto a canvas expanded to contain the result.
///
/// `matrix` is `[[a, b], [c, d]]`, and it takes a source point at offset `(x, y)` from the source's centre to the
/// offset `(a·x + b·y, c·x + d·y)` from the destination's centre. Offsets are in pixels with **y pointing down**, as
/// in every image, so:
///
/// | Map                                | `matrix`                         |
/// |------------------------------------|----------------------------------|
/// | identity                           | `[[1, 0], [0, 1]]`               |
/// | mirror left to right               | `[[-1, 0], [0, 1]]`              |
/// | mirror top to bottom               | `[[1, 0], [0, -1]]`              |
/// | turn clockwise by `t`              | `[[cos t, -sin t], [sin t, cos t]]` |
/// | scale by `(sx, sy)`                | `[[sx, 0], [0, sy]]`             |
///
/// and a product of them is applied right to left, as matrices are: `turn · scale` scales the picture in its own
/// frame first and then turns it. That is the order a preview of a mirrored, rotated photograph wants, because a
/// mirror then follows the photograph's own axis.
///
/// The destination is the result's bounding box rounded outward, `ceil(w·|a| + h·|b|)` by `ceil(w·|c| + h·|d|)`,
/// and **at least 1x1** for a non-empty source. A map that squashes an axis to zero therefore answers a line one
/// pixel thick through the centre, and a map that squashes both answers the single centre pixel, rather than an
/// empty image. An empty source answers an empty image whatever the map.
///
/// Everything else is [`rotate`](super::rotate)'s, and `rotate` is this function with a turn for its matrix:
/// each destination pixel is mapped back through the inverse map and sampled bilinearly, weighted by alpha so a
/// transparent neighbour cannot bleed its colour into the edge; the area no source pixel covers is **fully
/// transparent**; the result **carries alpha** (`Rgb8` → `Rgba8`, `Rgb16` → `Rgba16`, `Luma8` → `LumaA8`,
/// `Rgb32F` → `Rgba32F`, and an input with alpha keeps its own type); and **bit depth is preserved**.
///
/// The canvas is as large as the map makes it, so a map that enlarges by a thousand allocates a canvas a million
/// times the source's area: bounding the scale is the caller's business.
///
/// ```
/// use image::{DynamicImage, RgbImage};
/// use rust_sak::image::transform;
///
/// let source = DynamicImage::ImageRgb8(RgbImage::new(240, 120));
///
/// // Halfway through a mirror: squashed to half its width.
/// let squashed = transform(&source, [[0.5, 0.0], [0.0, 1.0]]);
/// assert_eq!((squashed.width(), squashed.height()), (120, 120));
///
/// // At the middle of the mirror: a line one pixel thick.
/// let line = transform(&source, [[0.0, 0.0], [0.0, 1.0]]);
/// assert_eq!((line.width(), line.height()), (1, 120));
/// ```
#[must_use]
pub fn transform(image: &DynamicImage, matrix: [[f64; 2]; 2]) -> DynamicImage {
    map_promoted(image, &Warp::new(matrix))
}

/// An operation on an alpha-bearing buffer, whatever its pixel type. It is what lets one promotion of a
/// [`DynamicImage`] to its alpha-bearing sibling serve every geometric function of the module.
pub(super) trait BufferOp {
    fn apply<P>(&self, source: &ImageBuffer<P, Vec<P::Subpixel>>) -> ImageBuffer<P, Vec<P::Subpixel>>
    where
        P: Pixel + 'static,
        P::Subpixel: Subpixel;
}

/// Promotes `image` to its alpha-bearing sibling, keeping its depth, and applies `op` to it.
pub(super) fn map_promoted(image: &DynamicImage, op: &impl BufferOp) -> DynamicImage {
    match image {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLumaA8(_) => {
            DynamicImage::ImageLumaA8(op.apply(&image.to_luma_alpha8()))
        }
        DynamicImage::ImageLuma16(_) | DynamicImage::ImageLumaA16(_) => {
            DynamicImage::ImageLumaA16(op.apply(&image.to_luma_alpha16()))
        }
        DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgba16(_) => {
            DynamicImage::ImageRgba16(op.apply(&image.to_rgba16()))
        }
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => {
            DynamicImage::ImageRgba32F(op.apply(&image.to_rgba32f()))
        }
        // `Rgb8`, `Rgba8`, and whatever `DynamicImage` gains next: eight-bit RGBA loses nothing that the
        // enumerated arms above would have kept, so it is the right landing place for an unknown variant.
        _ => DynamicImage::ImageRgba8(op.apply(&image.to_rgba8())),
    }
}

/// A linear map and the way back from it.
///
/// The inverse is carried rather than always computed, because a caller that knows it exactly should not have it
/// recomputed with rounding: a turn's inverse is its transpose, while `cos² + sin²` computed in floating point is
/// not always exactly 1.
pub(super) struct Warp {
    forward: [[f64; 2]; 2],
    inverse: Inverse,
}

enum Inverse {
    /// The map is invertible, and this is its inverse.
    Exact([[f64; 2]; 2]),
    /// The map squashes the plane onto a line through the centre, along the unit `direction`. A destination
    /// offset `p` is drawn from the source offset `along · (direction · p)`, and only within half a pixel of
    /// the line.
    Line { direction: [f64; 2], along: [f64; 2] },
    /// The map squashes the plane to a point: the centre.
    Point,
}

impl Warp {
    /// A warp through `forward`, inverting it.
    pub(super) fn new(forward: [[f64; 2]; 2]) -> Self {
        let [[a, b], [c, d]] = forward;
        let determinant = a.mul_add(d, -b * c);

        // Relative to the map's own size, so a map that is merely small (a thumbnail's 0.001) still inverts,
        // and only one that has actually lost a dimension takes the degenerate paths.
        let size = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
        if size == 0.0 || !size.is_finite() {
            return Self {
                forward,
                inverse: Inverse::Point,
            };
        }

        if determinant.abs() > size * size * 1e-12 {
            let inverse = [[d / determinant, -b / determinant], [-c / determinant, a / determinant]];
            return Self::with_inverse(forward, inverse);
        }

        // Rank one: both columns lie along one direction. The longer one names it; `along` is the row that takes
        // a source offset to its distance along that direction, divided by its own squared length so a
        // destination distance maps back to the shortest source offset that lands there.
        let (first, second) = ([a, c], [b, d]);
        let column = if first[0].hypot(first[1]) >= second[0].hypot(second[1]) {
            first
        } else {
            second
        };
        let length = column[0].hypot(column[1]);
        let direction = [column[0] / length, column[1] / length];

        let row = [
            direction[0].mul_add(a, direction[1] * c),
            direction[0].mul_add(b, direction[1] * d),
        ];
        let norm = row[0].mul_add(row[0], row[1] * row[1]);

        Self {
            forward,
            inverse: Inverse::Line {
                direction,
                along: [row[0] / norm, row[1] / norm],
            },
        }
    }

    /// A warp through `forward` whose exact inverse the caller already knows.
    pub(super) const fn with_inverse(forward: [[f64; 2]; 2], inverse: [[f64; 2]; 2]) -> Self {
        Self {
            forward,
            inverse: Inverse::Exact(inverse),
        }
    }
}

impl BufferOp for Warp {
    fn apply<P>(&self, source: &ImageBuffer<P, Vec<P::Subpixel>>) -> ImageBuffer<P, Vec<P::Subpixel>>
    where
        P: Pixel + 'static,
        P::Subpixel: Subpixel,
    {
        let (source_width, source_height) = source.dimensions();

        let [[a, b], [c, d]] = self.forward;
        let (w, h) = (f64::from(source_width), f64::from(source_height));
        let width = round_outward(w * a.abs() + h * b.abs());
        let height = round_outward(w * c.abs() + h * d.abs());

        // An empty source has nothing to draw, so it answers its own (transparent) bounding box as it stands.
        if source_width == 0 || source_height == 0 {
            return ImageBuffer::from_pixel(width, height, zeroed::<P>());
        }

        // At least one pixel each way, so a squash to a line or a point draws that line or point.
        let (width, height) = (width.max(1), height.max(1));
        let mut destination = ImageBuffer::from_pixel(width, height, zeroed::<P>());

        // Pixel centres sit at integer indices, so the centre of a `w`-wide image is at `w / 2 - 0.5`.
        let source_center = (w / 2.0 - 0.5, h / 2.0 - 0.5);
        let destination_center = (f64::from(width) / 2.0 - 0.5, f64::from(height) / 2.0 - 0.5);

        for y in 0..height {
            let offset_y = f64::from(y) - destination_center.1;

            for x in 0..width {
                let offset_x = f64::from(x) - destination_center.0;

                let (sample_x, sample_y) = match &self.inverse {
                    Inverse::Exact([[ia, ib], [ic, id]]) => (
                        offset_x.mul_add(*ia, offset_y * ib),
                        offset_y.mul_add(*id, offset_x * ic),
                    ),
                    Inverse::Line { direction, along } => {
                        let distance = offset_x.mul_add(direction[0], offset_y * direction[1]);

                        // Off the line by more than half a pixel is off the drawing: the line is one pixel thick.
                        let across = offset_x.mul_add(direction[1], -offset_y * direction[0]);
                        if across.abs() > 0.5 {
                            continue;
                        }

                        (along[0] * distance, along[1] * distance)
                    }
                    Inverse::Point => (0.0, 0.0),
                };

                let Some(pixel) = sample(source, sample_x + source_center.0, sample_y + source_center.1) else {
                    continue;
                };

                destination.put_pixel(x, y, pixel);
            }
        }

        destination
    }
}

/// The subpixel types a [`DynamicImage`] is made of, and how each one crosses the `f32` accumulator the sampler
/// works in.
///
/// It exists because the round trip is not uniform: an integral subpixel has to round to nearest and saturate,
/// while an `f32` one must pass through untouched — rounding it would quantize every value to 0 or 1.
pub(super) trait Subpixel: Primitive + 'static {
    fn to_accumulator(self) -> f32;
    fn from_accumulator(value: f32) -> Self;
}

impl Subpixel for u8 {
    fn to_accumulator(self) -> f32 {
        f32::from(self)
    }

    fn from_accumulator(value: f32) -> Self {
        value.round().clamp(0.0, f32::from(Self::MAX)) as Self
    }
}

impl Subpixel for u16 {
    fn to_accumulator(self) -> f32 {
        f32::from(self)
    }

    fn from_accumulator(value: f32) -> Self {
        value.round().clamp(0.0, f32::from(Self::MAX)) as Self
    }
}

impl Subpixel for f32 {
    fn to_accumulator(self) -> f32 {
        self
    }

    fn from_accumulator(value: f32) -> Self {
        value
    }
}

/// The largest number of channels any [`DynamicImage`] pixel has, and so the width of the accumulator.
const MAX_CHANNELS: usize = 4;

/// Bilinearly samples `source` at a real-valued coordinate, returning `None` where no source pixel covers it.
///
/// Colors are accumulated weighted by their own alpha and divided back out at the end, so a neighbor that is
/// transparent contributes its coverage but not its color. Blending a transparent black neighbor in directly is
/// what gives a naively rotated photograph a dark fringe along its new edges.
fn sample<P>(source: &ImageBuffer<P, Vec<P::Subpixel>>, x: f64, y: f64) -> Option<P>
where
    P: Pixel + 'static,
    P::Subpixel: Subpixel,
{
    let (width, height) = source.dimensions();

    // Every caller promoted its buffer, so the last channel is the alpha the sampler weights by.
    let alpha = P::CHANNEL_COUNT as usize - 1;

    let left = x.floor();
    let top = y.floor();

    // A coordinate is covered while its floor is within one pixel of the image, which is what lets the outermost
    // half-pixel of the source blend out to transparent instead of ending on a hard, aliased edge.
    if left < -1.0 || top < -1.0 || left >= f64::from(width) || top >= f64::from(height) {
        return None;
    }

    // Both are within one pixel of the image, so an `i64` holds them whatever the dimensions.
    let (left, top) = (left as i64, top as i64);
    let (fraction_x, fraction_y) = ((x - left as f64) as f32, (y - top as f64) as f32);

    let weights = [
        (left, top, (1.0 - fraction_x) * (1.0 - fraction_y)),
        (left + 1, top, fraction_x * (1.0 - fraction_y)),
        (left, top + 1, (1.0 - fraction_x) * fraction_y),
        (left + 1, top + 1, fraction_x * fraction_y),
    ];

    let mut accumulator = [0.0_f32; MAX_CHANNELS];
    let mut coverage = 0.0_f32;

    for (sample_x, sample_y, weight) in weights {
        if sample_x < 0 || sample_y < 0 || sample_x >= i64::from(width) || sample_y >= i64::from(height) {
            continue;
        }

        let pixel = source.get_pixel(sample_x as u32, sample_y as u32);
        let values = pixel.channels();

        let weighted_alpha = values[alpha].to_accumulator() * weight;
        for channel in 0..alpha {
            accumulator[channel] += values[channel].to_accumulator() * weighted_alpha;
        }
        coverage += weighted_alpha;
    }

    // Every covering neighbor was fully transparent, so the destination keeps the transparent pixel it started as.
    if coverage <= 0.0 {
        return None;
    }

    let mut pixel = zeroed::<P>();
    let values = pixel.channels_mut();
    for channel in 0..alpha {
        values[channel] = P::Subpixel::from_accumulator(accumulator[channel] / coverage);
    }
    values[alpha] = P::Subpixel::from_accumulator(coverage);

    Some(pixel)
}

/// A fully transparent pixel of `P`: all channels at zero, alpha included.
fn zeroed<P: Pixel>() -> P
where
    P::Subpixel: Subpixel,
{
    *P::from_slice(&[P::Subpixel::from_accumulator(0.0); MAX_CHANNELS][..P::CHANNEL_COUNT as usize])
}

/// Rounds a bounding-box dimension outward, tolerating the last few bits of floating-point noise.
///
/// A bare `ceil` would answer 268 for a box that is 267.0000000001 wide only because `cos` and `sin` are not
/// exact, so the value is first settled to six decimal places — far finer than any real dimension, far coarser
/// than the error.
fn round_outward(value: f64) -> u32 {
    let settled = (value * 1e6).round() / 1e6;

    settled.ceil().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use ::image::{DynamicImage, ImageBuffer, Rgb, RgbImage, Rgba, RgbaImage, imageops};

    use super::*;
    use crate::image::rotate;

    /// An asymmetric gradient with a marker in one corner, so every mirror and turn is visible in the pixels.
    fn marked() -> DynamicImage {
        let mut image = RgbImage::new(60, 36);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = Rgb([(x * 4) as u8, (y * 7) as u8, 90]);
        }
        for y in 0..6 {
            for x in 0..6 {
                image.put_pixel(x, y, Rgb([255, 0, 0]));
            }
        }

        DynamicImage::ImageRgb8(image)
    }

    fn turn(degrees: f64) -> [[f64; 2]; 2] {
        let (sin, cos) = degrees.to_radians().sin_cos();

        [[cos, -sin], [sin, cos]]
    }

    #[test]
    fn the_identity_returns_the_picture() {
        let source = marked();

        assert_eq!(
            transform(&source, [[1.0, 0.0], [0.0, 1.0]]).to_rgba8(),
            source.to_rgba8()
        );
    }

    #[test]
    fn mirrors_equal_the_image_crate_flips() {
        let source = marked();
        let promoted = source.to_rgba8();

        assert_eq!(
            transform(&source, [[-1.0, 0.0], [0.0, 1.0]]).to_rgba8(),
            imageops::flip_horizontal(&promoted),
        );
        assert_eq!(
            transform(&source, [[1.0, 0.0], [0.0, -1.0]]).to_rgba8(),
            imageops::flip_vertical(&promoted),
        );
        assert_eq!(
            transform(&source, [[-1.0, 0.0], [0.0, -1.0]]).to_rgba8(),
            imageops::rotate180(&promoted),
        );
    }

    #[test]
    fn a_turn_equals_rotate() {
        let source = marked();

        for degrees in [12.0, 30.0, 45.0, 135.0, -20.0, 300.0] {
            let turned = transform(&source, turn(degrees)).to_rgba8();
            let rotated = rotate(&source, degrees).to_rgba8();

            assert_eq!(turned.dimensions(), rotated.dimensions(), "{degrees} degrees");

            // The numeric inverse of a turn can differ from its transpose in the last bit, which may move a
            // channel by one where a sample lands exactly between two rounding steps; it may move nothing more.
            for (a, b) in turned.pixels().zip(rotated.pixels()) {
                for channel in 0..4 {
                    assert!(
                        a.0[channel].abs_diff(b.0[channel]) <= 1,
                        "{degrees} degrees: {a:?} against {b:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_mirror_on_a_turned_picture_follows_its_own_axis() {
        // `turn · mirror`: mirrored in the picture's own frame, then turned. That equals turning the mirrored
        // picture, which is what a preview of a rotated, mirrored photograph has to show.
        let source = marked();
        let mirrored = DynamicImage::ImageRgba8(imageops::flip_horizontal(&source.to_rgba8()));

        let [[a, b], [c, d]] = turn(30.0);
        let composed = transform(&source, [[-a, b], [-c, d]]).to_rgba8();
        let expected = rotate(&mirrored, 30.0).to_rgba8();

        assert_eq!(composed.dimensions(), expected.dimensions());
        for (left, right) in composed.pixels().zip(expected.pixels()) {
            for channel in 0..4 {
                assert!(
                    left.0[channel].abs_diff(right.0[channel]) <= 1,
                    "{left:?} against {right:?}"
                );
            }
        }
    }

    #[test]
    fn a_squash_scales_the_canvas() {
        let squashed = transform(&marked(), [[0.5, 0.0], [0.0, 1.0]]);

        assert_eq!((squashed.width(), squashed.height()), (30, 36));
    }

    #[test]
    fn a_zero_scale_axis_gives_a_one_pixel_line() {
        let source = DynamicImage::ImageRgb8(RgbImage::from_pixel(60, 36, Rgb([200, 40, 40])));

        let vertical = transform(&source, [[0.0, 0.0], [0.0, 1.0]]).to_rgba8();
        assert_eq!(vertical.dimensions(), (1, 36));
        assert!(vertical.pixels().all(|pixel| pixel.0 == [200, 40, 40, 255]));

        let horizontal = transform(&source, [[1.0, 0.0], [0.0, 0.0]]).to_rgba8();
        assert_eq!(horizontal.dimensions(), (60, 1));
        assert!(horizontal.pixels().all(|pixel| pixel.0 == [200, 40, 40, 255]));

        // Both axes at zero: the centre, as a single pixel.
        let point = transform(&source, [[0.0, 0.0], [0.0, 0.0]]).to_rgba8();
        assert_eq!(point.dimensions(), (1, 1));
        assert_eq!(point.get_pixel(0, 0).0, [200, 40, 40, 255]);
    }

    #[test]
    fn a_squashed_leaning_picture_is_a_leaning_line() {
        // Turned 30 degrees, then squashed to nothing across its width: a line along the turned vertical, one
        // pixel thick, so the canvas is the line's bounding box and its corners are transparent.
        let source = DynamicImage::ImageRgb8(RgbImage::from_pixel(60, 100, Rgb([200, 40, 40])));
        let [[a, b], [c, d]] = turn(30.0);
        let line = transform(&source, [[a * 0.0, b], [c * 0.0, d]]).to_rgba8();

        // The line runs 100 * sin 30 = 50 across and 100 * cos 30 = 86.6 down.
        assert_eq!(line.dimensions(), (50, 87));
        assert_eq!(line.get_pixel(0, 0).0[3], 0);
        assert_eq!(line.get_pixel(49, 86).0[3], 0);

        let drawn = line.pixels().filter(|pixel| pixel.0[3] > 0).count();
        assert!(
            (80..=200).contains(&drawn),
            "{drawn} pixels drawn for a line about 100 long"
        );
        assert!(
            line.pixels()
                .filter(|pixel| pixel.0[3] > 0)
                .all(|pixel| pixel.0[..3] == [200, 40, 40])
        );
    }

    #[test]
    fn uncovered_corners_are_transparent() {
        let source = DynamicImage::ImageRgb8(RgbImage::from_pixel(120, 80, Rgb([200, 40, 40])));
        let [[a, b], [c, d]] = turn(30.0);
        let warped = transform(&source, [[a * 0.6, -b], [c * 0.6, -d]]).to_rgba8();

        let (width, height) = warped.dimensions();
        for (x, y) in [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)] {
            assert_eq!(warped.get_pixel(x, y).0, [0, 0, 0, 0], "corner ({x}, {y})");
        }
        assert_eq!(warped.get_pixel(width / 2, height / 2).0, [200, 40, 40, 255]);
    }

    #[test]
    fn sixteen_bits_keep_their_depth() {
        let mut source = ImageBuffer::<Rgb<u16>, Vec<u16>>::new(1024, 4);
        for (x, _, pixel) in source.enumerate_pixels_mut() {
            let value = (x * 64) as u16;
            *pixel = Rgb([value, u16::MAX - value, value / 2]);
        }
        let source = DynamicImage::ImageRgb16(source);

        let DynamicImage::ImageRgba16(warped) = transform(&source, [[-0.7, 0.0], [0.0, 1.0]]) else {
            panic!("a 16-bit source must warp to a 16-bit result");
        };

        let mut values = warped
            .pixels()
            .filter(|pixel| pixel.0[3] == u16::MAX)
            .map(|pixel| pixel.0[0])
            .collect::<Vec<_>>();
        values.sort_unstable();
        values.dedup();

        assert!(values.len() > 256, "only {} distinct levels survived", values.len());
        assert!(
            values.iter().any(|value| value % 257 != 0),
            "every level landed on the 8-bit grid"
        );
    }

    #[test]
    fn floats_keep_their_depth() {
        let mut source = ImageBuffer::<Rgb<f32>, Vec<f32>>::new(24, 10);
        for (x, y, pixel) in source.enumerate_pixels_mut() {
            *pixel = Rgb([x as f32 / 24.0, y as f32 / 10.0, 0.25]);
        }
        let source = DynamicImage::ImageRgb32F(source);

        let DynamicImage::ImageRgba32F(mirrored) = transform(&source, [[-1.0, 0.0], [0.0, 1.0]]) else {
            panic!("a 32-float source must warp to a 32-float result");
        };
        assert_eq!(mirrored, imageops::flip_horizontal(&source.to_rgba32f()));

        // Off the pixel grid the values are blended, not quantized: a 0.5 squash lands between two columns.
        let DynamicImage::ImageRgba32F(squashed) = transform(&source, [[0.5, 0.0], [0.0, 1.0]]) else {
            panic!("a 32-float source must warp to a 32-float result");
        };
        let red = squashed.get_pixel(6, 5).0[0];
        assert!(red > 0.0 && red < 1.0 && (red * 255.0).fract() != 0.0, "red {red}");
    }

    #[test]
    fn alpha_is_kept_and_promoted() {
        let rgba = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, Rgba([10, 20, 30, 128])));
        let mirrored = transform(&rgba, [[-1.0, 0.0], [0.0, 1.0]]);

        assert!(matches!(mirrored, DynamicImage::ImageRgba8(_)));
        assert_eq!(mirrored.to_rgba8().get_pixel(3, 3).0, [10, 20, 30, 128]);
        assert!(matches!(
            transform(&marked(), [[0.5, 0.0], [0.0, 1.0]]),
            DynamicImage::ImageRgba8(_)
        ));
    }

    #[test]
    fn an_empty_image_warps_to_an_empty_image() {
        let source = DynamicImage::ImageRgb8(RgbImage::new(0, 0));

        let warped = transform(&source, [[0.0, 0.0], [0.0, 1.0]]);
        assert_eq!((warped.width(), warped.height()), (0, 0));
    }
}

//! Separable box blur kernel for the Box Blur built-in effect.
//!
//! The working-frame seam stays straight-alpha, and the kernel blurs premultiplied
//! color so fully transparent pixels cannot bleed their color into visible ones.
//! Each line is split into overlapping windows with a shared interior.
//! Positive partial sums preserve faint coverage even next to bright pixels.
//! Out-of-frame runs are weighted by their lengths, so the authored radius
//! of 30000 does not require padding or thousands of reads per output.
//!
//! A fractional radius weights the two samples just outside the integer window,
//! matching the fractional box kernel used by the Gaussian blur, so a radius of
//! `1.5` is a 3-tap window plus two half-weight neighbours rather than a rounded
//! integer window.

use serde::{Deserialize, Serialize};

/// Largest authored blur radius in pixels, taken from the effect list range.
pub const BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS: f32 = 30_000.0;
/// Smallest authored iteration count.
pub const BOX_BLUR_AUTHOR_MIN_ITERATIONS: i64 = 1;
/// Largest authored iteration count.
pub const BOX_BLUR_AUTHOR_MAX_ITERATIONS: i64 = 50;

/// Maximum authored radius of a final-mask feather.
pub const MATTE_FEATHER_MAX_RADIUS: f32 = 100.0;

pub(crate) const MATTE_FEATHER_DOMAIN: crate::EffectColorDomainContract =
    crate::EffectColorDomainContract {
        input: crate::EffectColorDomain::AlphaMask,
        output: crate::EffectColorDomain::AlphaMask,
    };

/// Fractional box controls shared by the scalar and device matte feather.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatteFeatherKernel {
    box_radius: f32,
}

impl MatteFeatherKernel {
    /// The existing Gaussian approximation uses three separable box rounds.
    pub const ITERATIONS: u32 = crate::adjustment::GAUSSIAN_BOX_PASS_COUNT as u32;

    pub(crate) fn from_authored_radius(radius: f32) -> Option<Self> {
        if !(0.0..=MATTE_FEATHER_MAX_RADIUS).contains(&radius) {
            return None;
        }
        let kernel = crate::adjustment::gaussian_fractional_box_kernel(radius);
        Some(Self {
            box_radius: kernel.whole_radius as f32 + kernel.edge_weight,
        })
    }

    pub(crate) fn render_op(self) -> crate::EffectRenderOp {
        crate::EffectRenderOp::BoxBlur {
            radius: self.box_radius,
            iterations: Self::ITERATIONS,
            direction: BoxBlurDirection::HorizontalAndVertical,
            repeat_edge_pixels: true,
        }
    }

    pub(crate) fn for_graph_op(
        op: &crate::EffectRenderOp,
        domain: crate::EffectColorDomainContract,
    ) -> Option<Self> {
        let crate::EffectRenderOp::BoxBlur {
            radius,
            iterations: Self::ITERATIONS,
            direction: BoxBlurDirection::HorizontalAndVertical,
            repeat_edge_pixels: true,
        } = *op
        else {
            return None;
        };
        let max = Self::from_authored_radius(MATTE_FEATHER_MAX_RADIUS)?.box_radius;
        (domain == MATTE_FEATHER_DOMAIN && radius > f32::EPSILON && radius <= max)
            .then_some(Self { box_radius: radius })
    }

    /// The canonical box radius already includes the fractional outer pair of taps.
    pub fn box_radius(self) -> f32 {
        self.box_radius
    }
}

/// Largest input halo the planner is asked to materialize as an explicit ROI
/// expansion. Wider kernels are expressed as a full-frame input instead.
const MAX_BOX_BLUR_INPUT_HALO_PIXELS: u64 = 4_096;

/// Axis set a single Box Blur instance repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoxBlurDirection {
    /// Blur rows and columns.
    HorizontalAndVertical,
    /// Blur rows only.
    Horizontal,
    /// Blur columns only.
    Vertical,
}

impl BoxBlurDirection {
    /// Every direction in authoring menu order.
    pub const ALL: [Self; 3] = [
        Self::HorizontalAndVertical,
        Self::Horizontal,
        Self::Vertical,
    ];

    /// Stable persistence key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::HorizontalAndVertical => "horizontal_and_vertical",
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    /// Parses a persistence key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "horizontal_and_vertical" => Some(Self::HorizontalAndVertical),
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }

    /// Menu label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::HorizontalAndVertical => "水平和垂直",
            Self::Horizontal => "水平",
            Self::Vertical => "垂直",
        }
    }

    /// Whether this direction repeats a row pass.
    pub const fn blurs_horizontal(self) -> bool {
        matches!(self, Self::HorizontalAndVertical | Self::Horizontal)
    }

    /// Whether this direction repeats a column pass.
    pub const fn blurs_vertical(self) -> bool {
        matches!(self, Self::HorizontalAndVertical | Self::Vertical)
    }
}

/// Normalizes an authored radius, rejecting non-finite and negative values.
pub(crate) fn valid_box_blur_radius(radius: f32) -> Option<f32> {
    (radius.is_finite() && (0.0..=BOX_BLUR_AUTHOR_MAX_RADIUS_PIXELS).contains(&radius))
        .then_some(radius)
}

/// Input halo of one Box Blur instance, per axis.
///
/// Returns `None` when the exact halo exceeds the explicit-expansion limit; the
/// caller then declares a full-frame input, which is conservative but never
/// smaller than the real read extent.
pub(crate) fn box_blur_input_halo(radius: f32, iterations: u32) -> Option<u32> {
    let radius = valid_box_blur_radius(radius)?;
    let per_pass = if radius <= f32::EPSILON {
        0
    } else {
        radius.ceil() as u64
    };
    let total = per_pass.checked_mul(u64::from(iterations.max(1)))?;
    if total > MAX_BOX_BLUR_INPUT_HALO_PIXELS {
        return None;
    }
    u32::try_from(total).ok()
}

/// Per-axis input halo of one Box Blur instance.
///
/// An axis that is not blurred reads no neighbour, so its halo is zero.
pub(crate) fn box_blur_axis_halo(
    radius: f32,
    iterations: u32,
    direction: BoxBlurDirection,
) -> Option<(u32, u32)> {
    let halo = box_blur_input_halo(radius, iterations)?;
    Some((
        if direction.blurs_horizontal() {
            halo
        } else {
            0
        },
        if direction.blurs_vertical() { halo } else { 0 },
    ))
}

/// Blurs one straight-alpha f32 frame in place.
///
/// Returns `false` when the arguments do not describe a blur, so callers can
/// report the same unsupported-parameter path as other render ops instead of
/// silently returning an unblurred frame.
pub fn box_blur_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    radius: f32,
    iterations: u32,
    direction: BoxBlurDirection,
    repeat_edge_pixels: bool,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_box_blur_f32_controlled(
        pixels,
        width,
        height,
        radius,
        iterations,
        direction,
        repeat_edge_pixels,
        &mut checkpoint,
    )
    .is_ok_and(|applied| applied)
}

/// Applies the blur to one region of a straight-alpha f32 frame.
///
/// The caller owns the region extent and its halo; the kernel only needs the
/// buffer geometry, exactly like the Gaussian blur path.
pub(crate) fn apply_box_blur_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    radius: f32,
    iterations: u32,
    direction: BoxBlurDirection,
    repeat_edge_pixels: bool,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(radius) = valid_box_blur_radius(radius) else {
        return Ok(false);
    };
    BoxKernel::new(radius).apply(
        working,
        [width, height],
        iterations,
        direction,
        f32::from(repeat_edge_pixels),
        checkpoint,
    )
}

/// Symmetric unit-weight window and its two fractional pairs. A box blur
/// uses just the first pair. Integrating a linear reconstruction over an
/// axial line segment can also reach the next pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxKernel {
    whole_radius: u32,
    fraction: f32,
    outer: f32,
}

impl BoxKernel {
    // Keep the outer weight separate: adding it to a large integer radius
    // and taking the fractional part again loses small contributions.
    pub(crate) fn gaussian(radius: f32) -> Self {
        let kernel = crate::adjustment::gaussian_fractional_box_kernel(radius);
        let window = Self {
            whole_radius: kernel.whole_radius as u32,
            fraction: kernel.edge_weight,
            outer: 0.,
        };
        if window.is_identity() {
            Self::new(0.)
        } else {
            window
        }
    }

    /// Split a nonnegative pixel radius into integral and fractional parts.
    pub fn new(radius: f32) -> Self {
        let radius = radius.max(0.);
        Self {
            whole_radius: radius.floor() as u32,
            fraction: radius.fract(),
            outer: 0.,
        }
    }

    /// Unit-height plateau and integrated linear basis functions at the ends.
    pub(crate) fn integrated(length: f32) -> Self {
        let half = f64::from(length) * 0.5;
        if half < 1. {
            // Central mass 1 - L/4 and two neighbours of mass L/8 each.
            return Self::new((half / (4. - 2. * half)) as f32);
        }
        let d = half.fract();
        Self {
            whole_radius: half as u32 - 1,
            fraction: (0.5 + d - 0.5 * d * d) as f32,
            outer: (0.5 * d * d) as f32,
        }
    }

    /// Radius of the unit-weight plateau.
    pub fn whole_radius(self) -> u32 {
        self.whole_radius
    }
    /// Weight one pixel beyond the plateau.
    pub fn fraction(self) -> f32 {
        self.fraction
    }
    /// Weight two pixels beyond the plateau.
    pub fn outer(self) -> f32 {
        self.outer
    }
    /// Total window weight used by the device.
    pub fn normalization(self) -> f32 {
        self.weight_sum() as f32
    }

    pub(crate) fn apply<E>(
        self,
        working: &mut [[f32; 4]],
        [width, height]: [usize; 2],
        iterations: u32,
        direction: BoxBlurDirection,
        repeat_edge_pixels: f32,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        let pixel_count = match width.checked_mul(height) {
            Some(pixel_count) if working.len() >= pixel_count => pixel_count,
            _ => return Ok(false),
        };
        let kernel = self;
        if kernel.is_identity() || pixel_count == 0 {
            return Ok(true);
        }
        let iterations = iterations.max(1);

        crate::straight_alpha::premultiply_rgba_controlled(
            &mut working[..pixel_count],
            checkpoint,
        )?;
        let mut scratch = vec![[0.0_f32; 4]; pixel_count];
        let mut working_is_source = true;
        for _ in 0..iterations {
            for axis in direction.axes() {
                let pass = AxisPass {
                    axis,
                    width,
                    height,
                    kernel,
                    repeat: f64::from(repeat_edge_pixels),
                };
                if working_is_source {
                    pass.apply(&working[..pixel_count], &mut scratch, checkpoint)?;
                } else {
                    pass.apply(&scratch, &mut working[..pixel_count], checkpoint)?;
                }
                working_is_source = !working_is_source;
            }
        }
        if !working_is_source {
            working[..pixel_count].copy_from_slice(&scratch);
        }
        crate::straight_alpha::unpremultiply_rgba_controlled(
            &mut working[..pixel_count],
            checkpoint,
        )?;
        Ok(true)
    }

    pub(crate) fn is_identity(self) -> bool {
        self.whole_radius == 0 && self.fraction <= f32::EPSILON
    }

    fn weight_sum(self) -> f64 {
        2.0 * f64::from(self.whole_radius)
            + 1.0
            + 2.0 * (f64::from(self.fraction) + f64::from(self.outer))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    Horizontal,
    Vertical,
}

/// One output span fits in a kernel footprint. All its windows share an
/// interior and differ only by a suffix on the left and a prefix on the
/// right. Use positive sums throughout: subtracting adjacent large prefixes
/// can erase the only contributing sample on a low-coverage edge.
struct BoxStrip<'a> {
    input: &'a [[f32; 4]],
    extent: usize,
    stride: usize,
    kernel: BoxKernel,
    repeat: f64,
}

impl BoxStrip<'_> {
    fn filter<const N: usize>(
        &self,
        first: usize,
        count: usize,
        output: &mut [[f32; 4]],
        suffix: &mut [[f64; 4]],
    ) {
        let radius = self.kernel.whole_radius as usize;
        let fraction = f64::from(self.kernel.fraction);
        let outer = f64::from(self.kernel.outer);
        let denom = self.kernel.weight_sum();
        let last = self.extent - 1;
        let stride = self.stride;
        let sample = |index: usize| &self.input[index * stride..][..N];
        let at = |p: isize| {
            if (0..self.extent as isize).contains(&p) {
                Some((sample(p as usize), 1.))
            } else if self.repeat > 0. {
                Some((sample(p.clamp(0, last as isize) as usize), self.repeat))
            } else {
                None
            }
        };
        let accumulate = |sum: &mut [[f64; 4]; N], row: &[[f32; 4]], weight: f64| {
            for (s, p) in sum.iter_mut().zip(row) {
                for c in 0..4 {
                    s[c] += weight * f64::from(p[c]);
                }
            }
        };
        let left = |p: usize| p as isize - radius as isize;
        let right = |p: usize| (p + radius) as isize;

        let (suffix, _) = suffix.as_chunks_mut::<N>();
        // For output [start,end] the common part is [end-r, start+r].
        let mut start = first;
        while start < first + count {
            let end = (start + 2 * radius).min(first + count - 1);
            let mut sum = [[0.; 4]; N];
            for p in (start..=end).rev() {
                if p != end
                    && let Some((row, weight)) = at(left(p))
                {
                    accumulate(&mut sum, row, weight);
                }
                let mut partial = sum;
                if fraction > 0.
                    && let Some((row, weight)) = at(left(p) - 1)
                {
                    accumulate(&mut partial, row, fraction * weight);
                }
                if outer > 0.
                    && let Some((row, weight)) = at(left(p) - 2)
                {
                    accumulate(&mut partial, row, outer * weight);
                }
                suffix[p - start] = partial;
            }
            sum.fill([0.; 4]);
            if self.repeat > 0. {
                if left(end) < 0 {
                    accumulate(&mut sum, sample(0), -left(end) as f64 * self.repeat);
                }
                if start + radius > last {
                    accumulate(
                        &mut sum,
                        sample(last),
                        (start + radius - last) as f64 * self.repeat,
                    );
                }
            }
            for p in end.saturating_sub(radius)..=(start + radius).min(last) {
                accumulate(&mut sum, sample(p), 1.);
            }
            for p in start..=end {
                if p != start
                    && let Some((row, weight)) = at(right(p))
                {
                    accumulate(&mut sum, row, weight);
                }
                let mut partial = sum;
                if fraction > 0.
                    && let Some((row, weight)) = at(right(p) + 1)
                {
                    accumulate(&mut partial, row, fraction * weight);
                }
                if outer > 0.
                    && let Some((row, weight)) = at(right(p) + 2)
                {
                    accumulate(&mut partial, row, outer * weight);
                }
                for ((dest, s), t) in output[(p - first) * stride..][..N]
                    .iter_mut()
                    .zip(partial)
                    .zip(&suffix[p - start])
                {
                    for c in 0..4 {
                        dest[c] = ((t[c] + s[c]) / denom) as f32;
                    }
                }
            }
            start = end + 1;
        }
    }
}

const COLUMN_LANES: usize = 16;
const MAX_BANDS_IN_FLIGHT: usize = 16;

// Short spans need only a few sums. Keep these in the stack frame.
const INLINE_SUFFIX: usize = 4;
#[derive(Clone, Copy)]
struct AxisPass {
    axis: Axis,
    width: usize,
    height: usize,
    kernel: BoxKernel,
    repeat: f64,
}

impl AxisPass {
    // Fix the grouping independently of the machine's core count, including
    // the sum order on partial bands. Limit repeated scans of a tall window.
    fn rows(self) -> usize {
        match self.axis {
            Axis::Horizontal => self.height.min(32),
            Axis::Vertical => self.height.div_ceil(MAX_BANDS_IN_FLIGHT).max(8).min(self.height),
        }
    }

    fn suffix_len(self) -> usize {
        let taps = 2 * self.kernel.whole_radius as usize + 1;
        match self.axis {
            Axis::Horizontal => self.width.min(taps),
            Axis::Vertical => {
                self.rows().min(taps)
                    * if self.width >= COLUMN_LANES {
                        COLUMN_LANES
                    } else {
                        1
                    }
            }
        }
    }

    fn render(self, source: &[[f32; 4]], first: usize, band: &mut [[f32; 4]]) {
        if band.is_empty() {
            return;
        }
        let Self { width, height, kernel, repeat, axis } = self;
        let mut inline = [[0.; 4]; INLINE_SUFFIX];
        let mut heap;
        let suffix = if self.suffix_len() <= INLINE_SUFFIX {
            inline.as_mut_slice()
        } else {
            heap = vec![[0.; 4]; self.suffix_len()];
            heap.as_mut_slice()
        };
        match axis {
            Axis::Horizontal => {
                for (y, row) in band.chunks_exact_mut(width).enumerate() {
                    BoxStrip {
                        input: &source[(first + y) * width..],
                        stride: 1,
                        extent: width,
                        kernel,
                        repeat,
                    }
                    .filter::<1>(0, width, row, suffix);
                }
            }
            Axis::Vertical => {
                let count = band.len() / width;
                let strip = |x: usize| BoxStrip {
                    input: &source[x..],
                    stride: width,
                    extent: height,
                    kernel,
                    repeat,
                };
                let full = width / COLUMN_LANES * COLUMN_LANES;
                for x in (0..full).step_by(COLUMN_LANES) {
                    strip(x).filter::<COLUMN_LANES>(first, count, &mut band[x..], suffix);
                }
                for x in full..width {
                    strip(x).filter::<1>(first, count, &mut band[x..], suffix);
                }
            }
        }
    }

    fn apply<E>(
        self,
        source: &[[f32; 4]],
        destination: &mut [[f32; 4]],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        crate::parallel::render_strides_controlled(
            destination,
            self.rows() * self.width,
            crate::parallel::worker_count(self.height).min(MAX_BANDS_IN_FLIGHT),
            |offset, band| {
                self.render(source, offset / self.width, band);
                Ok::<(), std::convert::Infallible>(())
            },
            |never| match never {},
            checkpoint,
        )
    }
}

impl BoxBlurDirection {
    fn axes(self) -> impl Iterator<Item = Axis> {
        [
            self.blurs_horizontal().then_some(Axis::Horizontal),
            self.blurs_vertical().then_some(Axis::Vertical),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn suffix_bytes(self, radius: f32, width: u32, height: u32) -> usize {
        BoxKernel::new(radius).suffix_bytes(self, width, height)
    }
}

impl BoxKernel {
    pub(crate) fn suffix_bytes(
        self,
        direction: BoxBlurDirection,
        width: u32,
        height: u32,
    ) -> usize {
        if width == 0 || height == 0 || self.is_identity() {
            return 0;
        }
        let kernel = self;
        direction
            .axes()
            .map(|axis| {
                let pass = AxisPass {
                    axis,
                    width: width as usize,
                    height: height as usize,
                    kernel,
                    repeat: 0.,
                };
                if pass.suffix_len() <= INLINE_SUFFIX {
                    return 0;
                }
                let bands = (pass.height / pass.rows()).min(MAX_BANDS_IN_FLIGHT);
                bands * pass.suffix_len() * std::mem::size_of::<[f64; 4]>()
            })
            .max()
            .unwrap_or_default()
    }
}

/// A constant-color shadow only needs the coverage component. Each pass
/// writes a transpose, so both orientations read contiguous rows. Inclusive
/// prefixes avoid an extra element even on a one-pixel-wide frame.
pub(crate) fn blur_coverage<E>(
    coverage: &mut [f32],
    width: usize,
    height: usize,
    radius: f32,
    iterations: u32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let kernel = BoxKernel::new(radius);
    if kernel.is_identity() || coverage.is_empty() {
        return Ok(());
    }
    let mut scratch = vec![0.; coverage.len()];
    let mut prefix = vec![0.0_f64; width.max(height)];
    let whole = kernel.whole_radius as usize;
    let weight = f64::from(kernel.fraction);
    let scale = kernel.weight_sum();
    let mut axis = |input: &[f32], output: &mut [f32], columns: usize| -> Result<(), E> {
        let rows = input.len() / columns;
        for (y, line) in input.chunks_exact(columns).enumerate() {
            checkpoint()?;
            let mut total = 0.;
            for (sum, &value) in prefix.iter_mut().zip(line) {
                total += f64::from(value);
                *sum = total;
            }
            for x in 0..columns {
                let left = x.saturating_sub(whole);
                let right = (x + whole).min(columns - 1);
                let mut sum = prefix[right] - if left == 0 { 0. } else { prefix[left - 1] };
                if kernel.fraction > 0.0 {
                    if left > 0 {
                        sum += weight * f64::from(line[left - 1]);
                    }
                    if right + 1 < columns {
                        sum += weight * f64::from(line[right + 1]);
                    }
                }
                output[x * rows + y] = (sum / scale) as f32;
            }
        }
        Ok(())
    };
    for _ in 0..iterations {
        axis(coverage, &mut scratch, width)?;
        axis(&scratch, coverage, height)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_blur_positive_windows_keep_the_only_faint_contributor() {
        let mut row = [[0.; 4]; 8];
        row[0] = [1.; 4];
        row[5] = [2., -0.5, 1., 1e-25];
        assert!(box_blur_frame_f32(
            &mut row,
            8,
            1,
            1.,
            1,
            BoxBlurDirection::Horizontal,
            false
        ));
        assert_eq!(row[3], [0.; 4]);
        assert_eq!(row[4], [2., -0.5, 1., 1e-25f32 / 3.]);
        assert_eq!(row[6], row[4]);
    }

    #[test]
    fn box_blur_bands_match_direct_convolution_across_blocks_and_edges() {
        let (width, height) = (35, 73);
        let input: Vec<_> = (0..width * height)
            .map(|i| {
                let v = (i * 17 % 113) as f32 / 112.;
                [3. * v - 1., 0.25 - v, 2., (i % 7) as f32 / 6.]
            })
            .collect();
        for radius in [0.0001f32, 0.5, 1., 5.25, 42.75] {
            for repeat in [false, true] {
                let mut actual = input.clone();
                assert!(box_blur_frame_f32(
                    &mut actual,
                    width,
                    height,
                    radius,
                    2,
                    BoxBlurDirection::HorizontalAndVertical,
                    repeat
                ));
                let mut expected = input.clone();
                for pixel in &mut expected {
                    let alpha = pixel[3];
                    for v in &mut pixel[..3] {
                        *v *= alpha;
                    }
                }
                for stride in [1, width, 1, width] {
                    let previous = expected.clone();
                    let length = if stride == 1 { width } else { height };
                    for (i, out) in expected.iter_mut().enumerate() {
                        let position = i / stride % length;
                        let mut sum = [0f64; 4];
                        let edge = radius.ceil() as isize;
                        for offset in -edge..=edge {
                            let p = position as isize + offset;
                            let index = p.clamp(0, length as isize - 1);
                            if !repeat && index != p {
                                continue;
                            }
                            let v = previous[i - position * stride + index as usize * stride];
                            let weight =
                                (1. + f64::from(radius) - offset.unsigned_abs() as f64).min(1.);
                            for c in 0..4 {
                                sum[c] += weight * f64::from(v[c]);
                            }
                        }
                        *out = sum.map(|s| (s / (1. + 2. * f64::from(radius))) as f32);
                    }
                }
                for (p, q) in expected.into_iter().zip(actual) {
                    let straight = crate::coverage::straight_rgba_from_premultiplied(p);
                    for c in 0..4 {
                        assert!(
                            (straight[c] - q[c]).abs() < 2e-6,
                            "{radius} {repeat} {straight:?} {q:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn box_blur_cancellation_is_observed_between_bands() {
        let mut pixels = vec![[1.; 4]; 128 * 128];
        let mut checks = 0;
        let result = apply_box_blur_f32_controlled(
            &mut pixels,
            128,
            128,
            37.5,
            50,
            BoxBlurDirection::HorizontalAndVertical,
            true,
            &mut || {
                checks += 1;
                if checks == 7 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(result, Err("cancelled"));
        assert_eq!(checks, 7);
    }

    #[test]
    fn scalar_coverage_matches_the_rgba_filter_on_both_axes() {
        for (w, h) in [(1, 17), (41, 1), (67, 35)] {
            for radius in [0.0, 0.375, 1., 4.25, 37.5, 15000.] {
                let mut scalar: Vec<_> = (0..w * h).map(|i| ((i * 17) % 23) as f32 / 22.).collect();
                let mut rgba: Vec<_> = scalar.iter().map(|a| [1., 0.25, 4., *a]).collect();
                let mut checkpoint = || Ok::<_, ()>(());
                blur_coverage(&mut scalar, w, h, radius, 3, &mut checkpoint).unwrap();
                apply_box_blur_f32_controlled(
                    &mut rgba,
                    w,
                    h,
                    radius,
                    3,
                    BoxBlurDirection::HorizontalAndVertical,
                    false,
                    &mut checkpoint,
                )
                .unwrap();
                for (value, reference) in scalar.iter().zip(&rgba) {
                    assert_eq!(*value, reference[3], "{w}x{h} radius {radius}");
                }
            }
        }
    }

    fn blur(
        pixels: Vec<[f32; 4]>,
        width: usize,
        radius: f32,
        iterations: u32,
        direction: BoxBlurDirection,
        repeat_edge_pixels: bool,
    ) -> Vec<[f32; 4]> {
        let height = pixels.len() / width;
        let mut pixels = pixels;
        assert!(box_blur_frame_f32(
            &mut pixels,
            width,
            height,
            radius,
            iterations,
            direction,
            repeat_edge_pixels
        ));
        pixels
    }

    fn gray(values: &[f32]) -> Vec<[f32; 4]> {
        values.iter().map(|value| [*value, *value, *value, 1.0]).collect()
    }

    #[test]
    fn direction_keys_are_stable_and_distinct() {
        let mut keys = Vec::new();
        for direction in BoxBlurDirection::ALL {
            keys.push(direction.key());
            assert_eq!(BoxBlurDirection::from_key(direction.key()), Some(direction));
            assert!(!direction.label().is_empty());
        }
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), BoxBlurDirection::ALL.len());
        assert_eq!(BoxBlurDirection::from_key("diagonal"), None);
    }

    #[test]
    fn zero_radius_is_identity() {
        let source = [[0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]];
        let output = blur(
            source.to_vec(),
            2,
            0.0,
            3,
            BoxBlurDirection::HorizontalAndVertical,
            true,
        );
        assert_eq!(output, source);
    }

    #[test]
    fn single_pass_averages_with_replicated_edges() {
        // A 1x3 row: the window of the first pixel reaches one sample before the
        // row, which replicates the first pixel.
        let output = blur(
            gray(&[0.0, 1.0, 0.0]),
            3,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        let expected = 1.0 / 3.0;
        for pixel in output {
            assert!((pixel[0] - expected).abs() < 1.0e-6, "{pixel:?}");
        }
    }

    #[test]
    fn non_repeating_edges_fade_instead_of_brightening() {
        // A uniform row stays uniform when the edge pixels repeat, but loses
        // weight when samples outside the row count as transparent.
        let repeated = blur(
            gray(&[10.0, 10.0, 10.0]),
            3,
            2.0,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        for pixel in repeated {
            assert!((pixel[0] - 10.0).abs() < 1.0e-6, "{pixel:?}");
        }
        let faded = blur(
            gray(&[10.0, 10.0, 10.0]),
            3,
            2.0,
            1,
            BoxBlurDirection::Horizontal,
            false,
        );
        // Every pixel now sees only the three samples inside the row but keeps
        // the five-sample normalization: coverage drops while the straight-alpha
        // color is restored by the unpremultiply.
        let expected_coverage = 3.0 / 5.0;
        for pixel in faded {
            assert!((pixel[0] - 10.0).abs() < 1.0e-6, "{pixel:?}");
            assert!((pixel[3] - expected_coverage).abs() < 1.0e-6, "{pixel:?}");
        }
    }

    #[test]
    fn iterations_compose_into_a_triangular_kernel() {
        let output = blur(
            gray(&[0.0, 0.0, 1.0, 0.0, 0.0]),
            5,
            1.0,
            2,
            BoxBlurDirection::Horizontal,
            true,
        );
        let expected = [1.0 / 9.0, 2.0 / 9.0, 3.0 / 9.0, 2.0 / 9.0, 1.0 / 9.0];
        for (pixel, expected) in output.iter().zip(expected) {
            assert!((pixel[0] - expected).abs() < 1.0e-6, "{pixel:?}");
        }
    }

    #[test]
    fn fractional_radius_weights_the_outside_samples() {
        // radius 0.5 keeps the center pixel at full weight and adds half of each
        // neighbour; the row [0, 1, 0] therefore spreads 1.0 into a 2-tap window.
        let output = blur(
            gray(&[0.0, 1.0, 0.0]),
            3,
            0.5,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        let total: f32 = output.iter().map(|pixel| pixel[0]).sum();
        assert!((total - 1.0).abs() < 1.0e-6, "{output:?}");
        assert!(output[1][0] > output[0][0]);
    }

    #[test]
    fn radius_wider_than_the_frame_stays_normalized() {
        let output = blur(
            gray(&[0.2, 0.4, 0.9]),
            3,
            30_000.0,
            1,
            BoxBlurDirection::HorizontalAndVertical,
            true,
        );
        // Edge replication weights the boundary samples for a kernel wider than
        // the frame, but the result must stay finite and uniform.
        for pixel in &output {
            assert!(pixel[0].is_finite(), "{output:?}");
            assert!((0.2..=0.9).contains(&pixel[0]), "{output:?}");
            assert!((pixel[0] - output[0][0]).abs() < 1.0e-3, "{output:?}");
        }
    }

    #[test]
    fn transparent_pixels_do_not_contaminate_visible_colors() {
        let source = vec![[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 1.0]];
        let output = blur(source, 2, 1.0, 1, BoxBlurDirection::Horizontal, true);
        // The fully transparent red pixel carries no premultiplied color, so the
        // opaque green pixel never picks up red. Its coverage drops to two of the
        // three samples, which the straight-alpha output reports as alpha 2/3.
        assert!((output[1][0]).abs() < 1.0e-6, "{:?}", output[1]);
        assert!((output[1][1] - 1.0).abs() < 1.0e-6, "{:?}", output[1]);
        assert!((output[1][3] - 2.0 / 3.0).abs() < 1.0e-6, "{:?}", output[1]);
    }

    #[test]
    fn vertical_direction_only_changes_columns() {
        let source = vec![
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ];
        let output = blur(source, 2, 1.0, 1, BoxBlurDirection::Vertical, true);
        assert!((output[0][0] - output[1][0]).abs() < f32::EPSILON);
        assert!(output[2][0] > output[1][0], "{output:?}");
    }

    #[test]
    fn hdr_values_are_averaged_without_clamping() {
        let output = blur(
            vec![
                [0.0, 0.0, 0.0, 1.0],
                [8.0, 0.0, 0.0, 1.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            3,
            1.0,
            1,
            BoxBlurDirection::Horizontal,
            true,
        );
        assert!(output[1][0] > 2.6, "{output:?}");
    }

    #[test]
    fn halo_and_axis_halo_describe_the_read_extent() {
        assert_eq!(box_blur_input_halo(1.0, 3), Some(3));
        assert_eq!(box_blur_input_halo(1.5, 2), Some(4));
        assert_eq!(box_blur_input_halo(0.0, 5), Some(0));
        assert_eq!(box_blur_input_halo(30_000.0, 50), None);
        assert_eq!(box_blur_input_halo(f32::NAN, 1), None);
        assert_eq!(box_blur_input_halo(-1.0, 1), None);
        assert_eq!(
            box_blur_axis_halo(2.0, 2, BoxBlurDirection::Horizontal),
            Some((4, 0))
        );
        assert_eq!(
            box_blur_axis_halo(2.0, 2, BoxBlurDirection::Vertical),
            Some((0, 4))
        );
    }
}

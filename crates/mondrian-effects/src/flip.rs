//! Reflection about an authored horizontal line, vertical line or both.
//! The percentage weights the reflected image, so 100% is a full flip.
//! Horizontal exchanges rows, vertical exchanges columns.

use crate::coverage::straight_rgba_from_premultiplied;

/// Largest authoring coordinate the centre accepts, in pixels.
pub const FLIP_MAX_CENTRE_PIXELS: f32 = 1_000_000.0;

/// Largest authoring blend percentage the effect accepts.
pub const FLIP_MAX_BLEND_PERCENT: f32 = 100.0;

/// Number of axis options the effect list declares.
pub const FLIP_AXIS_COUNT: usize = 3;

/// Blend values at or below this are treated as the untouched frame.
const BLEND_EPSILON: f32 = 1.0e-6;

/// The axis a flip mirrors across.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipAxis {
    /// Mirrors across a horizontal line, exchanging rows.
    Horizontal,
    /// Mirrors across a vertical line, exchanging columns.
    Vertical,
    /// Mirrors across both lines, a half turn about the centre.
    Both,
}

impl FlipAxis {
    /// Every axis, in the order the effect list declares them.
    pub const ALL: [Self; FLIP_AXIS_COUNT] = [Self::Horizontal, Self::Vertical, Self::Both];

    /// Returns the stable authoring key.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
            Self::Both => "both",
        }
    }

    /// Returns the one-based menu value the effect list declares.
    pub const fn as_menu(self) -> i64 {
        match self {
            Self::Horizontal => 1,
            Self::Vertical => 2,
            Self::Both => 3,
        }
    }

    /// Returns the value the GPU control block carries.
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Horizontal => 1,
            Self::Vertical => 2,
            Self::Both => 3,
        }
    }

    /// Resolves a stable authoring key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|axis| axis.as_key() == key)
    }

    /// Resolves a one-based menu value.
    pub fn from_menu(menu: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|axis| axis.as_menu() == menu)
    }
}

/// Reasons a flip grade can be rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipError {
    /// The blend percentage was not finite or outside `[0, 100]`.
    Blend,
    /// The centre or one of its coordinates was not finite or out of range.
    Centre,
}

impl std::fmt::Display for FlipError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blend => formatter.write_str("flip blend must be finite and within 0..=100"),
            Self::Centre => formatter.write_str("flip centre must be finite and within range"),
        }
    }
}

impl std::error::Error for FlipError {}

/// A validated flip configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlipGrade {
    axis: FlipAxis,
    centre: [f32; 2],
    blend: f32,
    reference_grid: Option<[u32; 2]>,
}

impl FlipGrade {
    /// Validates an authoring configuration.
    ///
    /// # Errors
    ///
    /// Returns [`FlipError::Blend`] when the percentage is not finite or lands
    /// outside `[0, 100]`, and [`FlipError::Centre`] when a centre coordinate
    /// is not finite or exceeds [`FLIP_MAX_CENTRE_PIXELS`] in magnitude.
    pub fn new(axis: FlipAxis, centre: [f32; 2], blend_percent: f32) -> Result<Self, FlipError> {
        if !blend_percent.is_finite() || !(0.0..=FLIP_MAX_BLEND_PERCENT).contains(&blend_percent) {
            return Err(FlipError::Blend);
        }
        if centre
            .iter()
            .any(|coordinate| !coordinate.is_finite() || coordinate.abs() > FLIP_MAX_CENTRE_PIXELS)
        {
            return Err(FlipError::Centre);
        }
        Ok(Self {
            axis,
            centre,
            blend: blend_percent / FLIP_MAX_BLEND_PERCENT,
            reference_grid: None,
        })
    }

    /// Returns the mirrored axis.
    pub const fn axis(&self) -> FlipAxis {
        self.axis
    }

    /// Returns the authored centre, in pixels.
    pub const fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// Returns the weight of the flipped frame, in `[0, 1]`.
    pub const fn blend(&self) -> f32 {
        self.blend
    }

    /// Returns whether the grade leaves the frame untouched.
    pub const fn is_identity(&self) -> bool {
        self.blend <= BLEND_EPSILON
    }

    /// Source position in authored pixel coordinates, before raster scaling.
    pub fn sample_position(&self, column: f64, row: f64) -> [f64; 2] {
        let centre_x = f64::from(self.centre[0]);
        let centre_y = f64::from(self.centre[1]);
        let mirror_x = match self.axis {
            FlipAxis::Horizontal => column,
            FlipAxis::Vertical | FlipAxis::Both => 2.0 * centre_x - column,
        };
        let mirror_y = match self.axis {
            FlipAxis::Vertical => row,
            FlipAxis::Horizontal | FlipAxis::Both => 2.0 * centre_y - row,
        };
        [mirror_x, mirror_y]
    }

    /// Applies the grade to a whole premultiplied frame.
    ///
    /// Returns whether any pixel changed.
    pub fn apply(&self, frame: &mut [[f32; 4]], width: usize, height: usize) -> bool {
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        apply::<false, _>(frame, width, height, self, &mut checkpoint).unwrap_or(false)
    }

    pub(crate) fn reference_centre(grid: [u32; 2]) -> Result<[f32; 2], FlipError> {
        if grid.iter().any(|&n| n == 0 || n > 2 * FLIP_MAX_CENTRE_PIXELS as u32 + 1) {
            return Err(FlipError::Centre);
        }
        Ok(grid.map(|n| (n - 1) as f32 * 0.5))
    }

    /// Bind the pixel coordinates to the grid on which the controls were
    /// authored. Older instances without a binding use absolute input pixels.
    pub(crate) fn with_reference_grid(mut self, grid: [u32; 2]) -> Result<Self, FlipError> {
        Self::reference_centre(grid)?;
        self.reference_grid = Some(grid);
        Ok(self)
    }

    fn axes(&self, width: usize, height: usize) -> [AxisMap; 2] {
        [
            AxisMap::new(
                self.axis != FlipAxis::Horizontal,
                self.centre[0],
                self.reference_grid.map(|g| g[0]),
                width,
            ),
            AxisMap::new(
                self.axis != FlipAxis::Vertical,
                self.centre[1],
                self.reference_grid.map(|g| g[1]),
                height,
            ),
        ]
    }

    /// Whether reflection is guaranteed to be a permutation on every grid.
    /// A literal centre can still align at a particular raster size.
    pub const fn is_frame_permutation(&self) -> bool {
        if let Some([w, h]) = self.reference_grid {
            let x =
                matches!(self.axis, FlipAxis::Horizontal) || 2. * self.centre[0] == (w - 1) as f32;
            let y =
                matches!(self.axis, FlipAxis::Vertical) || 2. * self.centre[1] == (h - 1) as f32;
            return x && y && self.blend == 1.;
        }
        false
    }

    /// Resolve an inverse reflection on the actual input grid. Split twice
    /// the centre into an integer translation and a shared bilinear phase.
    pub fn gpu_controls_for_extent(&self, width: u32, height: u32) -> [[f32; 4]; 2] {
        let [x, y] = self.axes(width as usize, height as usize);
        [
            [
                x.base as f32,
                y.base as f32,
                if self.is_identity() { 0. } else { self.blend },
                self.axis.as_u32() as f32,
            ],
            [x.fraction, y.fraction, 0., 0.],
        ]
    }

    /// Authored controls for graph identity. The second block records the
    /// optional reference grid. Use gpu_controls_for_extent when drawing.
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.centre[0],
                self.centre[1],
                self.blend,
                self.axis.as_u32() as f32,
            ],
            self.reference_grid.map_or([0.; 4], |[w, h]| [w as f32, h as f32, 0., 0.]),
        )
    }
}

/// Flips a straight-alpha frame about the authored axis.
///
/// Returns whether any pixel changed. A zero blend leaves the frame untouched.
pub fn flip_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &FlipGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_flip_f32_controlled(pixels, width, height, grade, &mut checkpoint).unwrap_or(false)
}

/// Flips a straight-alpha frame about the authored axis, with cancellation.
///
/// # Errors
///
/// Returns whatever `checkpoint` reports: [`FlipError`] variants are produced by
/// the grade itself before this call, so the error type stays generic.
pub(crate) fn apply_flip_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &FlipGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    apply::<true, _>(pixels, width, height, grade, checkpoint)
}

// Split 2c once, before subtracting the integer destination coordinate. The
// same phase applies across the entire grid, even at fractional centres.
#[derive(Clone, Copy)]
struct AxisMap {
    reflected: bool,
    base: i64,
    fraction: f32,
}

impl AxisMap {
    fn new(reflected: bool, centre: f32, reference: Option<u32>, size: usize) -> Self {
        let last = size as f64 - 1.;
        let twice = 2. * f64::from(centre);
        // Pixel centres have integer indices. Map the edges of the authoring
        // raster to the edges of the current raster, including proxy previews.
        let mapped = match reference {
            Some(extent) => (twice + 1.) * size as f64 / f64::from(extent) - 1.,
            None => twice,
        };
        // Beyond these limits every read clamps to the same edge.
        let origin = if reflected {
            mapped.clamp(-1., 2. * last + 1.)
        } else {
            0.
        };
        Self {
            reflected,
            base: origin.floor() as i64,
            fraction: (origin - origin.floor()) as f32,
        }
    }

    fn centred(self, size: usize) -> bool {
        !self.reflected || (self.base == size as i64 - 1 && self.fraction == 0.)
    }

    fn indices(self, index: usize, last: usize) -> (usize, usize) {
        if !self.reflected {
            return (index, index);
        }
        let pos = self.base - index as i64;
        let edge = |v: i64| v.clamp(0, last as i64) as usize;
        (edge(pos), edge(pos + 1))
    }
}

const CHUNK: usize = 65_536;

fn reverse<E>(
    pixels: &mut [[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    if pixels.len() <= CHUNK {
        pixels.reverse();
        return checkpoint();
    }
    let half = pixels.len() / 2;
    let (left, rest) = pixels.split_at_mut(half);
    let (_, right) = rest.split_at_mut(rest.len() - half);
    for (a, b) in left.chunks_mut(CHUNK).zip(right.rchunks_mut(CHUNK)) {
        for (p, q) in a.iter_mut().zip(b.iter_mut().rev()) {
            std::mem::swap(p, q);
        }
        checkpoint()?;
    }
    Ok(())
}

// At full weight the centred map is a permutation. Keep all channel bits,
// including hidden RGB. No allocation or coverage arithmetic is required.
fn permute<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    axis: FlipAxis,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    match axis {
        FlipAxis::Horizontal => {
            let half = pixels.len() / width / 2 * width;
            let (top, rest) = pixels.split_at_mut(half);
            for (a, b) in top.chunks_exact_mut(width).zip(rest.rchunks_exact_mut(width)) {
                for (p, q) in a.chunks_mut(CHUNK).zip(b.chunks_mut(CHUNK)) {
                    p.swap_with_slice(q);
                    checkpoint()?;
                }
            }
        }
        FlipAxis::Vertical => {
            for row in pixels.chunks_exact_mut(width) {
                reverse(row, checkpoint)?;
            }
        }
        FlipAxis::Both => reverse(pixels, checkpoint)?,
    }
    Ok(())
}

fn associate([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    let a = a.clamp(0., 1.);
    [r * a, g * a, b * a, a]
}

fn mix(a: [f32; 4], b: [f32; 4], weight: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] * (1. - weight) + b[i] * weight)
}

fn apply<const STRAIGHT: bool, E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &FlipGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0
        || height == 0
        || width.checked_mul(height) != Some(pixels.len())
        || grade.is_identity()
    {
        return Ok(false);
    }
    checkpoint()?;
    let [x, y] = grade.axes(width, height);
    if grade.blend == 1. && x.centred(width) && y.centred(height) {
        permute(pixels, width, grade.axis, checkpoint)?;
        return Ok(true);
    }
    let exact = grade.blend == 1. && x.fraction == 0. && y.fraction == 0.;
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(CHUNK) {
        if STRAIGHT && !exact {
            source.extend(chunk.iter().copied().map(associate));
        } else {
            source.extend_from_slice(chunk);
        }
        checkpoint()?;
    }

    // Batch parallel work but keep checkpoints on the calling thread, even
    // for rasters with only a single unusually wide scanline.
    const BATCH: usize = 1 << 20;
    let rows = (BATCH / width).max(1);
    for start in (0..height).step_by(rows) {
        let end = (start + rows).min(height);
        for left in (0..width).step_by(BATCH) {
            let right = (left + BATCH).min(width);
            crate::parallel::for_each_row_band(pixels, width, start..end, |first, band| {
                for (i, line) in band.chunks_exact_mut(width).enumerate() {
                    let row = first + i;
                    let (y0, y1) = y.indices(row, height - 1);
                    let top = &source[y0 * width..][..width];
                    let bottom = &source[y1 * width..][..width];
                    for (j, pixel) in line[left..right].iter_mut().enumerate() {
                        let column = left + j;
                        let (x0, x1) = x.indices(column, width - 1);
                        if exact {
                            *pixel = top[x0];
                            continue;
                        }
                        let horizontal = |line: &[[f32; 4]]| {
                            if x.fraction == 0. {
                                line[x0]
                            } else {
                                mix(line[x0], line[x1], x.fraction)
                            }
                        };
                        let mut value = horizontal(top);
                        if y.fraction != 0. {
                            value = mix(value, horizontal(bottom), y.fraction);
                        }
                        if grade.blend != 1. {
                            value = mix(source[row * width + column], value, grade.blend);
                        }
                        *pixel = if STRAIGHT {
                            straight_rgba_from_premultiplied(value)
                        } else {
                            value
                        };
                    }
                }
            });
            checkpoint()?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 5;
    const HEIGHT: usize = 3;

    fn grade(axis: FlipAxis, centre: [f32; 2], blend: f32) -> FlipGrade {
        FlipGrade::new(axis, centre, blend).expect("the grade must validate")
    }

    fn gradient_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = Vec::with_capacity(width * height);
        for row in 0..height {
            for column in 0..width {
                let value = (column + row * width) as f32 / 20.0;
                pixels.push([value, 0.5, 0.25, 1.0]);
            }
        }
        pixels
    }

    #[test]
    fn the_blend_and_centre_ranges_are_enforced() {
        let centre = [2.0, 1.0];
        assert_eq!(
            FlipGrade::new(FlipAxis::Both, centre, -1.0),
            Err(FlipError::Blend)
        );
        assert_eq!(
            FlipGrade::new(FlipAxis::Both, centre, 101.0),
            Err(FlipError::Blend)
        );
        assert_eq!(
            FlipGrade::new(FlipAxis::Both, centre, f32::NAN),
            Err(FlipError::Blend)
        );
        assert_eq!(
            FlipGrade::new(FlipAxis::Both, [f32::INFINITY, 1.0], 50.0),
            Err(FlipError::Centre)
        );
    }

    #[test]
    fn the_axis_menus_round_trip() {
        for axis in FlipAxis::ALL {
            assert_eq!(FlipAxis::from_key(axis.as_key()), Some(axis));
            assert_eq!(FlipAxis::from_menu(axis.as_menu()), Some(axis));
            assert_eq!(axis.as_u32() as i64, axis.as_menu());
        }
        assert_eq!(FlipAxis::ALL.len(), FLIP_AXIS_COUNT);
        assert_eq!(FlipAxis::from_menu(4), None);
    }

    #[test]
    fn a_zero_blend_is_the_untouched_frame() {
        let original = gradient_frame(WIDTH, HEIGHT);
        let mut pixels = original.clone();
        assert!(!flip_frame_f32(
            &mut pixels,
            WIDTH,
            HEIGHT,
            &grade(FlipAxis::Both, [2.0, 1.0], 0.0)
        ));
        assert_eq!(pixels, original);
    }

    #[test]
    fn a_horizontal_axis_exchanges_rows_about_the_centre() {
        let original = gradient_frame(WIDTH, HEIGHT);
        let mut pixels = original.clone();
        assert!(flip_frame_f32(
            &mut pixels,
            WIDTH,
            HEIGHT,
            &grade(FlipAxis::Horizontal, [2.0, 1.0], 100.0)
        ));
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                let mirrored = (HEIGHT - 1 - row) * WIDTH + column;
                assert_eq!(pixels[row * WIDTH + column], original[mirrored]);
            }
        }
    }

    #[test]
    fn a_vertical_axis_exchanges_columns_about_the_centre() {
        let original = gradient_frame(WIDTH, HEIGHT);
        let mut pixels = original.clone();
        assert!(flip_frame_f32(
            &mut pixels,
            WIDTH,
            HEIGHT,
            &grade(FlipAxis::Vertical, [2.0, 1.0], 100.0)
        ));
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                let mirrored = row * WIDTH + (WIDTH - 1 - column);
                assert_eq!(pixels[row * WIDTH + column], original[mirrored]);
            }
        }
    }

    #[test]
    fn both_axes_are_a_half_turn() {
        let original = gradient_frame(WIDTH, HEIGHT);
        let mut pixels = original.clone();
        assert!(flip_frame_f32(
            &mut pixels,
            WIDTH,
            HEIGHT,
            &grade(FlipAxis::Both, [2.0, 1.0], 100.0)
        ));
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                let rotated = (HEIGHT - 1 - row) * WIDTH + (WIDTH - 1 - column);
                assert_eq!(pixels[row * WIDTH + column], original[rotated]);
            }
        }
    }

    #[test]
    fn the_centre_pixel_is_a_fixed_point() {
        for axis in FlipAxis::ALL {
            let grade = grade(axis, [2.0, 1.0], 100.0);
            let position = grade.sample_position(2.0, 1.0);
            assert!((position[0] - 2.0).abs() <= 1e-9);
            assert!((position[1] - 1.0).abs() <= 1e-9);
        }
    }

    #[test]
    fn a_half_blend_sits_between_the_two_frames() {
        let original = gradient_frame(WIDTH, HEIGHT);
        let mut pixels = original.clone();
        flip_frame_f32(
            &mut pixels,
            WIDTH,
            HEIGHT,
            &grade(FlipAxis::Vertical, [2.0, 1.0], 50.0),
        );
        let row = 1;
        let left = row * WIDTH;
        let right = row * WIDTH + WIDTH - 1;
        let expected = 0.5 * (original[left][0] + original[right][0]);
        assert!((pixels[left][0] - expected).abs() <= 1e-6);
    }

    #[test]
    fn sampling_outside_the_frame_clamps_to_the_edge() {
        let mut pixels = vec![[0.2, 0.4, 0.6, 1.0]; WIDTH * HEIGHT];
        let grade = grade(FlipAxis::Both, [-10.0, -10.0], 100.0);
        assert!(flip_frame_f32(&mut pixels, WIDTH, HEIGHT, &grade));
        for pixel in &pixels {
            assert!((pixel[0] - 0.2).abs() <= 1e-6);
            assert!((pixel[1] - 0.4).abs() <= 1e-6);
        }
    }

    #[test]
    fn transparent_neighbours_do_not_tint_visible_pixels() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 0.0]; WIDTH * HEIGHT];
        pixels[2] = [0.4, 0.4, 0.4, 0.5];
        let grade = grade(FlipAxis::Vertical, [2.5, 0.0], 100.0);
        assert!(flip_frame_f32(&mut pixels, WIDTH, HEIGHT, &grade));
        let moved = 3;
        assert!((pixels[moved][3] - 0.5).abs() <= 1e-6);
        assert!((pixels[moved][0] - 0.4).abs() <= 1e-6);
    }

    #[test]
    fn extended_range_values_survive_a_flip() {
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; WIDTH * HEIGHT];
        pixels[4] = [2.5, -0.75, 1.25, 1.0];
        let grade = grade(FlipAxis::Vertical, [2.0, 0.0], 100.0);
        assert!(flip_frame_f32(&mut pixels, WIDTH, HEIGHT, &grade));
        let moved = 0;
        assert!((pixels[moved][0] - 2.5).abs() <= 1e-5);
        assert!((pixels[moved][1] + 0.75).abs() <= 1e-5);
    }

    #[test]
    fn the_whole_frame_entry_agrees_with_the_controlled_entry() {
        let mut through_entry = gradient_frame(WIDTH, HEIGHT);
        let mut through_control = gradient_frame(WIDTH, HEIGHT);
        let grade = grade(FlipAxis::Both, [1.5, 0.5], 75.0);
        let entry_changed = flip_frame_f32(&mut through_entry, WIDTH, HEIGHT, &grade);
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        let control_changed =
            apply_flip_f32_controlled(&mut through_control, WIDTH, HEIGHT, &grade, &mut checkpoint)
                .expect("the checkpoint never fails");
        assert_eq!(entry_changed, control_changed);
        assert_eq!(through_entry, through_control);
    }

    #[test]
    fn empty_geometry_is_rejected() {
        let mut pixels: Vec<[f32; 4]> = Vec::new();
        let grade = grade(FlipAxis::Horizontal, [0.0, 0.0], 100.0);
        assert!(!flip_frame_f32(&mut pixels, 0, 0, &grade));
        assert_eq!(
            grade.sample_position(3.0, 4.0),
            [3.0, -4.0],
            "an axis through the origin mirrors the row coordinate"
        );
    }

    #[test]
    fn full_weight_permutations_preserve_every_channel_on_even_odd_and_singleton_axes() {
        for (w, h) in [(4, 3), (7, 4), (1, 17), (18, 1), (131_077, 1)] {
            let mut original = gradient_frame(w, h);
            original[0] = [2.5, -1., 1., 0.];
            original[1] = [0.1, -0.33, 2.4, 1. / 65535.];
            for axis in FlipAxis::ALL {
                let mut output = original.clone();
                let grade = grade(axis, [(w - 1) as f32 * 0.5, (h - 1) as f32 * 0.5], 100.);
                assert!(flip_frame_f32(&mut output, w, h, &grade));
                for (index, pixel) in output.iter().enumerate() {
                    let x = index % w;
                    let y = index / w;
                    let row = if axis == FlipAxis::Vertical {
                        y
                    } else {
                        h - 1 - y
                    };
                    let col = if axis == FlipAxis::Horizontal {
                        x
                    } else {
                        w - 1 - x
                    };
                    assert_eq!(
                        pixel.map(f32::to_bits),
                        original[row * w + col].map(f32::to_bits)
                    );
                }
                assert!(flip_frame_f32(&mut output, w, h, &grade));
                assert_eq!(output, original);
            }
        }
    }

    #[test]
    fn fractional_flip_mixes_once_in_associated_coverage() {
        let mut input = [
            [4., -1., 3., 1. / 65535.],
            [91., 0., 3., 0.],
            [1., 0., 0., 0.],
        ];
        let mut associated = input.map(associate);
        let grade = grade(FlipAxis::Vertical, [1.125, 0.], 50.);
        assert!(grade.apply(&mut associated, 3, 1));
        assert!(flip_frame_f32(&mut input, 3, 1, &grade));
        assert_eq!(associated.map(straight_rgba_from_premultiplied), input);
        assert_eq!(input[2], [4., -1., 3., 0.375 / 65535.]);
        assert_eq!(input[1], [0.; 4]);
    }

    #[test]
    fn cancellation_keeps_the_destination_straight_during_copy_and_large_scanlines() {
        let width = (1 << 20) + 3;
        let original = [2., -1., 4., 0.25];
        let mut pixels = vec![original; width];
        let grade = grade(FlipAxis::Vertical, [100.25, 0.], 100.);
        for stop in [2, 2 + width.div_ceil(CHUNK)] {
            let mut calls = 0;
            let result = apply_flip_f32_controlled(&mut pixels, width, 1, &grade, &mut || {
                calls += 1;
                if calls == stop {
                    Err("stop")
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err("stop"));
            assert!(pixels.iter().all(|p| *p == original));
        }
        assert!(!flip_frame_f32(&mut pixels, usize::MAX, 2, &grade));
        assert!(!grade.apply(&mut pixels, width - 1, 1));
    }

    #[test]
    fn the_gpu_controls_carry_the_centre_weight_and_axis() {
        let grade = grade(FlipAxis::Vertical, [12.5, 7.25], 60.0);
        let (params, extra) = grade.gpu_controls();
        assert_eq!(params[0], 12.5);
        assert_eq!(params[1], 7.25);
        assert!((params[2] - 0.6).abs() <= 1e-6);
        assert_eq!(params[3], FlipAxis::Vertical.as_u32() as f32);
        assert_eq!(extra, [0.0; 4]);
    }
}

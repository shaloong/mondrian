//! Lens distortion correction and its inverse.
//!
//! The effect list gives a field of view, an inversion switch, a direction that
//! sets how the field of view is measured, a view centre, a best-pixels switch
//! and a resize mode, but it does not fix the projection. This module defines
//! one and documents it here so the CPU and the GPU agree and so the choice is
//! visible to anyone reading the effect:
//!
//! * the field of view spans the half extent chosen by the direction, so the
//!   focal length in pixels is `f = E / tan(fov / 2)`;
//! * a rectilinear sample at radius `r` corresponds to the angle
//!   `theta = atan(r / f)`, and the lens (fisheye) position of that sample is
//!   `f * theta`. Sampling the source at that radius therefore removes the
//!   barrel distortion. The inverse takes the tangent only on the
//!   front-facing hemisphere and extends the edge in the same direction.
//! * Zero field of view is an exact identity. Best pixels averages four
//!   subpixel positions during correction only.

mod projection;

/// Largest field of view the effect accepts, in degrees.
pub const LENS_DISTORTION_MAX_FOV_DEGREES: f32 = 180.0;
/// Smallest field of view the effect accepts, in degrees.
pub const LENS_DISTORTION_MIN_FOV_DEGREES: f32 = 0.0;
/// Largest view centre coordinate the effect accepts, in pixels.
pub const LENS_DISTORTION_MAX_CENTRE_PIXELS: f32 = 1_000_000.0;
/// Number of view-centre directions the effect declares.
pub const LENS_DISTORTION_DIRECTION_COUNT: usize = 3;
/// Number of resize modes the effect declares.
pub const LENS_DISTORTION_RESIZE_COUNT: usize = 4;

/// Axis the field of view is measured across.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensDistortionDirection {
    /// The field of view spans the frame width.
    Horizontal,
    /// The field of view spans the frame height.
    Vertical,
    /// The field of view spans the frame diagonal.
    Diagonal,
}

impl LensDistortionDirection {
    /// Every declared direction, in menu order.
    pub const ALL: [Self; LENS_DISTORTION_DIRECTION_COUNT] =
        [Self::Horizontal, Self::Vertical, Self::Diagonal];

    /// Stable authoring key.
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
            Self::Diagonal => "diagonal",
        }
    }

    /// Parses an authoring key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|entry| entry.as_key() == key)
    }

    /// Menu value the effect list uses for this direction.
    pub fn as_menu(self) -> i64 {
        match self {
            Self::Horizontal => 1,
            Self::Vertical => 2,
            Self::Diagonal => 3,
        }
    }

    /// Parses a menu value.
    pub fn from_menu(value: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|entry| entry.as_menu() == value)
    }

    /// Packed encoding used by the GPU controls.
    pub fn as_u32(self) -> u32 {
        self.as_menu() as u32
    }

    /// Half extent the field of view spans for a frame size.
    pub fn half_extent(self, width: usize, height: usize) -> f64 {
        let half_width = width as f64 * 0.5;
        let half_height = height as f64 * 0.5;
        match self {
            Self::Horizontal => half_width,
            Self::Vertical => half_height,
            Self::Diagonal => (half_width * half_width + half_height * half_height).sqrt(),
        }
    }
}

/// How the effect scales the frame to keep its corners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensDistortionResize {
    /// Leave the sampling scale alone.
    None,
    /// Scale up so the corners still sample inside the frame.
    Expand,
    /// Scale down so the frame fills the sampling area.
    Contract,
    /// Expand only when the distortion would pull the corners outside.
    Auto,
}

impl LensDistortionResize {
    /// Every declared resize mode, in menu order.
    pub const ALL: [Self; LENS_DISTORTION_RESIZE_COUNT] =
        [Self::None, Self::Expand, Self::Contract, Self::Auto];

    /// Stable authoring key.
    pub fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Expand => "expand",
            Self::Contract => "contract",
            Self::Auto => "auto",
        }
    }

    /// Parses an authoring key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|entry| entry.as_key() == key)
    }

    /// Menu value the effect list uses for this mode.
    pub fn as_menu(self) -> i64 {
        match self {
            Self::None => 1,
            Self::Expand => 2,
            Self::Contract => 3,
            Self::Auto => 4,
        }
    }

    /// Parses a menu value.
    pub fn from_menu(value: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|entry| entry.as_menu() == value)
    }

    /// Packed encoding used by the GPU controls.
    pub fn as_u32(self) -> u32 {
        self.as_menu() as u32
    }
}

/// Reason a grade could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensDistortionError {
    /// The field of view is not a finite number inside the declared window.
    FieldOfView,
    /// A view-centre coordinate is not finite.
    Centre,
}

impl std::fmt::Display for LensDistortionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FieldOfView => write!(
                formatter,
                "lens distortion field of view must be finite and between {LENS_DISTORTION_MIN_FOV_DEGREES} and {LENS_DISTORTION_MAX_FOV_DEGREES}"
            ),
            Self::Centre => write!(
                formatter,
                "lens distortion view centre must be finite and within {LENS_DISTORTION_MAX_CENTRE_PIXELS} pixels"
            ),
        }
    }
}

impl std::error::Error for LensDistortionError {}

/// Resolved authoring state for one lens distortion application.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LensDistortionGrade {
    field_of_view: f32,
    invert: bool,
    direction: LensDistortionDirection,
    centre: [f32; 2],
    reference_grid: Option<[u32; 2]>,
    best_pixels: bool,
    resize: LensDistortionResize,
}

impl LensDistortionGrade {
    /// Builds a grade from authored values.
    pub fn new(
        field_of_view: f32,
        invert: bool,
        direction: LensDistortionDirection,
        centre: [f32; 2],
        best_pixels: bool,
        resize: LensDistortionResize,
    ) -> Result<Self, LensDistortionError> {
        if !field_of_view.is_finite()
            || !(LENS_DISTORTION_MIN_FOV_DEGREES..=LENS_DISTORTION_MAX_FOV_DEGREES)
                .contains(&field_of_view)
        {
            return Err(LensDistortionError::FieldOfView);
        }
        for axis in centre {
            if !axis.is_finite() || axis.abs() > LENS_DISTORTION_MAX_CENTRE_PIXELS {
                return Err(LensDistortionError::Centre);
            }
        }
        Ok(Self {
            field_of_view,
            invert,
            direction,
            centre,
            reference_grid: None,
            best_pixels,
            resize,
        })
    }

    /// Authored field of view, in degrees.
    pub fn field_of_view(&self) -> f32 {
        self.field_of_view
    }

    /// Whether the distortion is put back instead of removed.
    pub fn inverts(&self) -> bool {
        self.invert
    }

    /// Axis the field of view is measured across.
    pub fn direction(&self) -> LensDistortionDirection {
        self.direction
    }

    /// Authored view centre, in pixels.
    pub fn centre(&self) -> [f32; 2] {
        self.centre
    }

    /// Persisted quality setting. See [Self::samples_per_axis] for effective sampling.
    pub fn uses_best_pixels(&self) -> bool {
        self.best_pixels
    }

    /// Resize mode applied to the sampling scale.
    pub fn resize(&self) -> LensDistortionResize {
        self.resize
    }

    /// A zero field of view leaves the frame exactly as it is.
    pub fn is_identity(&self) -> bool {
        self.field_of_view <= 1.0e-6
    }

    /// One sample per axis for the inverse, even when the persisted quality
    /// toggle is on. Restoring correction restores the authored quality.
    pub fn samples_per_axis(&self) -> u32 {
        if self.best_pixels && !self.invert {
            2
        } else {
            1
        }
    }

    pub(crate) fn with_reference_grid(
        mut self,
        grid: [u32; 2],
    ) -> Result<Self, LensDistortionError> {
        crate::resample::reference_midpoint(grid, LENS_DISTORTION_MAX_CENTRE_PIXELS)
            .ok_or(LensDistortionError::Centre)?;
        self.reference_grid = Some(grid);
        Ok(self)
    }

    pub(crate) fn reference_grid(&self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    fn projected_centre(&self, width: usize, height: usize) -> [f64; 2] {
        let mut c = self.centre.map(f64::from);
        if let Some(grid) = self.reference_grid {
            for i in 0..2 {
                c[i] = (c[i] + 0.5) * [width, height][i] as f64 / f64::from(grid[i]) - 0.5;
            }
        }
        c
    }

    /// Focal length at the actual raster. A rectilinear lens cannot reach
    /// 180 degrees. Use the closest representable interior angle at that stop.
    pub fn focal_length(&self, width: usize, height: usize) -> Option<f64> {
        if self.is_identity() || width == 0 || height == 0 {
            return None;
        }
        let fov = self.field_of_view.min(f32::from_bits(180f32.to_bits() - 1));
        Some(
            self.direction.half_extent(width, height)
                / (f64::from(fov) * std::f64::consts::PI / 360.).tan(),
        )
    }

    /// Forward scaling multiplies the projected radius. The inverse must
    /// undo that scaling before taking the tangent.
    pub fn resize_scale(&self, width: usize, height: usize) -> f64 {
        self.focal_length(width, height).map_or(1., |f| self.scale(width, height, f))
    }

    fn scale(&self, width: usize, height: usize, f: f64) -> f64 {
        let ratio = LensDistortionDirection::Diagonal.half_extent(width, height) / f;
        let compression = ratio.atan() / ratio;
        let forward = match self.resize {
            LensDistortionResize::None => 1.,
            LensDistortionResize::Expand => compression.recip(),
            LensDistortionResize::Contract => compression,
            LensDistortionResize::Auto => compression.recip().max(1.),
        };
        if self.invert {
            forward.recip()
        } else {
            forward
        }
    }

    /// Analytic source position, before clamping the two texture axes.
    pub fn sample_position(&self, column: f64, row: f64, width: usize, height: usize) -> [f64; 2] {
        let Some(focal) = self.focal_length(width, height) else {
            return [column, row];
        };
        let [cx, cy] = self.projected_centre(width, height);
        let dx = column - cx;
        let dy = row - cy;
        let radius = dx.hypot(dy);
        if radius == 0. {
            return [cx, cy];
        }
        let scale = self.scale(width, height, focal);
        let gain = if self.invert {
            let angle = radius * scale / focal;
            if angle >= std::f64::consts::FRAC_PI_2 {
                projection::OUTSIDE_GAIN
            } else {
                scale * (angle.tan() / angle)
            }
        } else {
            let ratio = radius / focal;
            scale * (ratio.atan() / ratio)
        };
        [cx + dx * gain, cy + dy * gain]
    }

    /// Applies the distortion to a premultiplied frame.
    pub fn apply(&self, frame: &mut [[f32; 4]], width: usize, height: usize) {
        let _ = projection::render::<false, _>(frame, width, height, *self, &mut || {
            Ok::<(), std::convert::Infallible>(())
        });
    }

    /// Packed GPU controls: `params` and `extra`.
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        (
            [
                self.centre[0],
                self.centre[1],
                self.field_of_view,
                if self.invert { 1.0 } else { 0.0 },
            ],
            [
                self.direction.as_u32() as f32,
                self.resize.as_u32() as f32,
                if self.best_pixels { 1.0 } else { 0.0 },
                0.0,
            ],
        )
    }
}

/// Applies the grade to a straight-alpha frame.
pub fn lens_distortion_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: LensDistortionGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_lens_distortion_f32_controlled(pixels, width, height, grade, &mut checkpoint)
        .unwrap_or(false)
}

/// Applies the grade to a straight-alpha frame, reporting a geometry mismatch as
/// `false`.
pub(crate) fn apply_lens_distortion_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: LensDistortionGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    projection::render::<true, _>(pixels, width, height, grade, checkpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(field_of_view: f32) -> LensDistortionGrade {
        LensDistortionGrade::new(
            field_of_view,
            false,
            LensDistortionDirection::Diagonal,
            [5.0, 4.0],
            false,
            LensDistortionResize::None,
        )
        .expect("grade")
    }

    fn gradient_frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                let value = 0.04 * column as f32 + 0.03 * row as f32;
                pixels[row * width + column] = [value, 1.0 - value, 0.25 + value * 0.5, 1.0];
            }
        }
        pixels
    }

    #[test]
    fn the_grade_rejects_a_field_of_view_outside_the_declared_window() {
        for value in [-1.0, 181.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                LensDistortionGrade::new(
                    value,
                    false,
                    LensDistortionDirection::Diagonal,
                    [0.0, 0.0],
                    false,
                    LensDistortionResize::None,
                )
                .expect_err("field of view must be rejected"),
                LensDistortionError::FieldOfView
            );
        }
    }

    #[test]
    fn the_grade_rejects_a_centre_that_is_not_finite() {
        assert_eq!(
            LensDistortionGrade::new(
                40.0,
                false,
                LensDistortionDirection::Diagonal,
                [f32::NAN, 0.0],
                false,
                LensDistortionResize::None,
            )
            .expect_err("centre must be rejected"),
            LensDistortionError::Centre
        );
    }

    #[test]
    fn directions_and_resize_modes_round_trip_through_their_keys_and_menus() {
        for direction in LensDistortionDirection::ALL {
            assert_eq!(
                LensDistortionDirection::from_key(direction.as_key()),
                Some(direction)
            );
            assert_eq!(
                LensDistortionDirection::from_menu(direction.as_menu()),
                Some(direction)
            );
            assert_eq!(direction.as_u32() as i64, direction.as_menu());
        }
        for resize in LensDistortionResize::ALL {
            assert_eq!(
                LensDistortionResize::from_key(resize.as_key()),
                Some(resize)
            );
            assert_eq!(
                LensDistortionResize::from_menu(resize.as_menu()),
                Some(resize)
            );
        }
        assert_eq!(
            LensDistortionDirection::ALL.len(),
            LENS_DISTORTION_DIRECTION_COUNT
        );
        assert_eq!(
            LensDistortionResize::ALL.len(),
            LENS_DISTORTION_RESIZE_COUNT
        );
        assert_eq!(LensDistortionDirection::from_menu(4), None);
        assert_eq!(LensDistortionResize::from_menu(5), None);
    }

    #[test]
    fn a_zero_field_of_view_is_an_identity() {
        let grade = grade(0.0);
        assert!(grade.is_identity());
        assert_eq!(grade.focal_length(11, 9), None);
        assert_eq!(grade.sample_position(3.0, 2.0, 11, 9), [3.0, 2.0]);
        let original = gradient_frame(11, 9);
        let mut pixels = original.clone();
        assert!(lens_distortion_frame_f32(&mut pixels, 11, 9, grade));
        assert_eq!(pixels, original);
    }

    #[test]
    fn the_view_centre_is_a_fixed_point() {
        let grade = grade(90.0);
        let centre = grade.centre();
        let position = grade.sample_position(f64::from(centre[0]), f64::from(centre[1]), 11, 9);
        assert!((position[0] - f64::from(centre[0])).abs() <= 1e-9);
        assert!((position[1] - f64::from(centre[1])).abs() <= 1e-9);
    }

    #[test]
    fn correcting_pulls_samples_towards_the_centre_and_inverting_pushes_them_out() {
        let centre = [5.0_f32, 4.0];
        let correcting = LensDistortionGrade::new(
            100.0,
            false,
            LensDistortionDirection::Diagonal,
            centre,
            false,
            LensDistortionResize::None,
        )
        .expect("correcting grade");
        let inverting = LensDistortionGrade::new(
            100.0,
            true,
            LensDistortionDirection::Diagonal,
            centre,
            false,
            LensDistortionResize::None,
        )
        .expect("inverting grade");
        let radius_of = |grade: &LensDistortionGrade| {
            let [x, y] = grade.sample_position(10.0, 4.0, 11, 9);
            ((x - 5.0).powi(2) + (y - 4.0).powi(2)).sqrt()
        };
        let corrected = radius_of(&correcting);
        let inverted = radius_of(&inverting);
        assert!(corrected < 5.0, "correcting must pull in, got {corrected}");
        assert!(inverted > 5.0, "inverting must push out, got {inverted}");
    }

    #[test]
    fn the_mapped_radius_matches_an_independent_projection() {
        let grade = LensDistortionGrade::new(
            80.0,
            false,
            LensDistortionDirection::Horizontal,
            [0.0, 0.0],
            false,
            LensDistortionResize::None,
        )
        .expect("grade");
        let half_extent = 24.0_f64;
        let half_angle = 80.0_f64 * std::f64::consts::PI / 360.0;
        let focal = half_extent / half_angle.tan();
        for radius in [1.0_f64, 4.5, 12.0] {
            let expected = focal * (radius / focal).atan();
            let [x, y] = grade.sample_position(radius, 0.0, 48, 32);
            let mapped = (x * x + y * y).sqrt();
            assert!(
                (mapped - expected).abs() <= 1e-9,
                "radius {radius}: expected {expected}, got {mapped}"
            );
        }
    }

    #[test]
    fn the_resize_modes_scale_the_sampling_radius() {
        let build = |resize| {
            LensDistortionGrade::new(
                120.0,
                false,
                LensDistortionDirection::Diagonal,
                [5.0, 4.0],
                false,
                resize,
            )
            .expect("grade")
        };
        assert!((build(LensDistortionResize::None).resize_scale(11, 9) - 1.0).abs() <= 1e-12);
        let expanded = build(LensDistortionResize::Expand).resize_scale(11, 9);
        let contracted = build(LensDistortionResize::Contract).resize_scale(11, 9);
        let automatic = build(LensDistortionResize::Auto).resize_scale(11, 9);
        assert!(expanded > 1.0, "expanding must scale up, got {expanded}");
        assert!(
            contracted < 1.0,
            "contracting must scale down, got {contracted}"
        );
        assert!((expanded * contracted - 1.0).abs() <= 1e-9);
        assert!(automatic >= 1.0);
    }

    #[test]
    fn a_corrected_frame_keeps_its_opaque_coverage() {
        let grade = grade(60.0);
        let mut pixels = gradient_frame(11, 9);
        assert!(lens_distortion_frame_f32(&mut pixels, 11, 9, grade));
        for pixel in &pixels {
            assert!((pixel[3] - 1.0).abs() <= 1e-6, "coverage {pixel:?}");
        }
    }

    #[test]
    fn transparent_neighbours_do_not_darken_the_visible_samples() {
        let grade = grade(140.0);
        let width = 9;
        let height = 7;
        let mut pixels = vec![[0.4_f32, 0.2, 0.6, 1.0]; width * height];
        for index in [0, 1, 7, 8] {
            pixels[index] = [0.0, 0.0, 0.0, 0.0];
        }
        assert!(lens_distortion_frame_f32(&mut pixels, width, height, grade));
        let sample = pixels[(height / 2) * width + width / 2];
        assert!(
            sample[0] > 0.3,
            "visible colour must survive, got {sample:?}"
        );
    }

    #[test]
    fn extended_range_samples_are_not_clamped() {
        let grade = grade(30.0);
        let width = 7;
        let height = 5;
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        pixels[2 * width + 3] = [2.5, -0.75, 1.25, 1.0];
        pixels[2 * width + 4] = [2.5, -0.75, 1.25, 1.0];
        assert!(lens_distortion_frame_f32(&mut pixels, width, height, grade));
        let brightest = pixels.iter().map(|pixel| pixel[0]).fold(f32::MIN, f32::max);
        assert!(
            brightest > 1.0,
            "extended range must survive, got {brightest}"
        );
    }

    #[test]
    fn best_pixels_averages_sub_samples_without_changing_the_result_shape() {
        let coarse = LensDistortionGrade::new(
            70.0,
            false,
            LensDistortionDirection::Diagonal,
            [5.0, 4.0],
            false,
            LensDistortionResize::None,
        )
        .expect("grade");
        let fine = LensDistortionGrade::new(
            70.0,
            false,
            LensDistortionDirection::Diagonal,
            [5.0, 4.0],
            true,
            LensDistortionResize::None,
        )
        .expect("grade");
        let mut first = gradient_frame(11, 9);
        let mut second = first.clone();
        assert!(lens_distortion_frame_f32(&mut first, 11, 9, coarse));
        assert!(lens_distortion_frame_f32(&mut second, 11, 9, fine));
        for (left, right) in first.iter().zip(second.iter()) {
            for channel in 0..4 {
                assert!(
                    (left[channel] - right[channel]).abs() <= 0.25,
                    "sub samples drifted too far: {left:?} vs {right:?}"
                );
            }
        }
    }

    #[test]
    fn a_geometry_mismatch_is_refused() {
        let mut pixels = gradient_frame(4, 3);
        let grade = grade(60.0);
        assert!(!lens_distortion_frame_f32(&mut pixels, 5, 3, grade));
        assert!(!lens_distortion_frame_f32(&mut pixels, 4, 4, grade));
        assert!(!lens_distortion_frame_f32(&mut pixels, 0, 0, grade));
    }

    #[test]
    fn the_inverse_undoes_resize_before_projection_and_never_changes_sides() {
        let centre = [959.5, 539.5];
        for direction in LensDistortionDirection::ALL {
            for resize in LensDistortionResize::ALL {
                let make = |invert| {
                    LensDistortionGrade::new(140., invert, direction, centre, true, resize).unwrap()
                };
                let fwd = make(false);
                let rev = make(true);
                assert_eq!((fwd.samples_per_axis(), rev.samples_per_axis()), (2, 1));
                assert!(rev.uses_best_pixels());
                for [x, y] in [[0., 0.], [959.5, 539.5], [960., 230.], [1919., 1079.]] {
                    let [a, b] = fwd.sample_position(x, y, 1920, 1080);
                    let [u, v] = rev.sample_position(a, b, 1920, 1080);
                    assert!(
                        (u - x).abs() < 1e-8 && (v - y).abs() < 1e-8,
                        "{direction:?} {resize:?}: {u},{v}"
                    );
                }
                let mut previous = 0.;
                for dx in 0..=960 {
                    let [x, y] = rev.sample_position(959.5 + f64::from(dx), 539.5, 1920, 1080);
                    assert_eq!(y, 539.5);
                    assert!(x.is_finite() && x >= previous);
                    previous = x;
                }
            }
        }
    }

    #[test]
    fn the_actual_raster_tracks_the_analytic_ray_including_poles_and_offscreen_centres() {
        let (w, h) = (159, 95);
        let src: Vec<_> = (0..w * h)
            .map(|i| [(i % w) as f32 / 158., (i / w) as f32 / 94., -2., 1.])
            .collect();
        for (i, centre) in [
            [79., 47.],
            [79.375, 46.625],
            [-13.5, 60.75],
            [1_000_000., -1_000_000.],
        ]
        .into_iter()
        .enumerate()
        {
            for fov in [0.0001, 70., 145., 180.] {
                for invert in [false, true] {
                    let grade = LensDistortionGrade::new(
                        fov,
                        invert,
                        LensDistortionDirection::ALL[i % 3],
                        centre,
                        true,
                        LensDistortionResize::ALL[i],
                    )
                    .unwrap();
                    let mut pixels = src.clone();
                    assert!(lens_distortion_frame_f32(&mut pixels, w, h, grade));
                    let n = grade.samples_per_axis();
                    for (index, p) in pixels.iter().enumerate() {
                        let mut expected = [0.; 2];
                        for j in 0..n {
                            for k in 0..n {
                                let pos = grade.sample_position(
                                    (index % w) as f64 + (f64::from(k) + 0.5) / f64::from(n) - 0.5,
                                    (index / w) as f64 + (f64::from(j) + 0.5) / f64::from(n) - 0.5,
                                    w,
                                    h,
                                );
                                for c in 0..2 {
                                    expected[c] +=
                                        (pos[c] / [158., 94.][c]).clamp(0., 1.) / f64::from(n * n);
                                }
                            }
                        }
                        for c in 0..2 {
                            assert!(
                                (expected[c] - f64::from(p[c])).abs() <= 1e-5,
                                "{index} {grade:?}: {expected:?} {p:?}"
                            );
                        }
                        assert_eq!(&p[2..], &[-2., 1.]);
                    }
                }
            }
        }
    }

    #[test]
    fn identity_and_cancellation_preserve_hidden_rgb_and_single_axes_are_supported() {
        let mut pixels = vec![[1.5, -2., 0.4, 0.]; 8192];
        let src = pixels.clone();
        assert!(lens_distortion_frame_f32(&mut pixels, 8192, 1, grade(0.)));
        assert_eq!(pixels, src);
        let mut calls = 0;
        assert_eq!(
            apply_lens_distortion_f32_controlled(&mut pixels, 128, 64, grade(90.), &mut || {
                calls += 1;
                if calls == 4 {
                    Err("stop")
                } else {
                    Ok(())
                }
            }),
            Err("stop")
        );
        assert_eq!(pixels, src);
        assert!(lens_distortion_frame_f32(&mut pixels, 1, 8192, grade(90.)));
        assert!(pixels.iter().all(|p| *p == [0.; 4]));
    }

    #[test]
    fn inverse_quality_is_inert_and_upload_layout_matches_the_exact_extent() {
        let make = |best| {
            LensDistortionGrade::new(
                145.,
                true,
                LensDistortionDirection::Horizontal,
                [18., 8.],
                best,
                LensDistortionResize::None,
            )
            .unwrap()
        };
        let mut a = gradient_frame(37, 17);
        let mut b = a.clone();
        assert!(lens_distortion_frame_f32(&mut a, 37, 17, make(true)));
        assert!(lens_distortion_frame_f32(&mut b, 37, 17, make(false)));
        assert_eq!(a, b);
        for g in [make(true), make(false), grade(0.), grade(90.)] {
            for (w, h) in [(1, 1), (37, 17), (4096, 2160)] {
                let packet = g.gpu_words(w, h).unwrap();
                assert_eq!(packet.len() as u64 * 4, g.gpu_upload_bytes(w, h));
            }
            assert!(g.gpu_words(0, 1).is_none());
        }
        assert!(make(true).gpu_words(u32::MAX, 1).is_none());
    }

    #[test]
    fn the_controls_pack_the_authored_state() {
        let grade = LensDistortionGrade::new(
            82.5,
            true,
            LensDistortionDirection::Vertical,
            [11.0, 7.5],
            true,
            LensDistortionResize::Contract,
        )
        .expect("grade");
        let (params, extra) = grade.gpu_controls();
        assert_eq!(params, [11.0, 7.5, 82.5, 1.0]);
        assert_eq!(extra, [2.0, 3.0, 1.0, 0.0]);
    }
}

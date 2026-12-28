//! Anaglyph / stereo combination with a primary view and a right auxiliary view.
//!
//! CPU Float32 reference for the `builtin.anaglyph_stereo` effect. The primary
//! raster carries the current graph output (or the resolved explicit left view)
//! and the auxiliary raster always carries the resolved right view. Sampling is
//! straight-alpha RGBA with transparent-border bilinear filtering, matching the
//! WGSL kernel used by the GPU spatial pipeline.

use std::hash::{Hash, Hasher};

use crate::AuxiliaryFloatFrame;
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use thiserror::Error;

const CHECKPOINT_STRIDE: usize = 4_096;
const DEFAULT_BALANCE: f32 = 8.0;

/// How the logical views are arranged into a single output raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnaglyphStereoViewMode {
    /// Side-by-side stereo image pair.
    StereoPair,
    /// Top/bottom stereo image pair.
    OverUnder,
    /// Interlaced rows: upper/even rows left, lower/odd rows right.
    InterlaceUpperLLowerR,
    /// Absolute difference of the two views.
    Difference,
    /// Red from the right view, green from the left view.
    RedGreenLr,
    /// Red from the left view, blue from the right view.
    RedBlueLr,
    /// Balanced red/green tint.
    BalancedRedGreenLr,
    /// Balanced red/blue tint.
    BalancedRedBlueLr,
    /// Balanced coloured red/blue fusion.
    BalancedColoredRedBlue,
}

impl AnaglyphStereoViewMode {
    /// Documented menu order.
    pub const ALL: [Self; 9] = [
        Self::StereoPair,
        Self::OverUnder,
        Self::InterlaceUpperLLowerR,
        Self::Difference,
        Self::RedGreenLr,
        Self::RedBlueLr,
        Self::BalancedRedGreenLr,
        Self::BalancedRedBlueLr,
        Self::BalancedColoredRedBlue,
    ];

    /// Stable property key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::StereoPair => "stereo_pair",
            Self::OverUnder => "over_under",
            Self::InterlaceUpperLLowerR => "interlace_upper_l_lower_r",
            Self::Difference => "difference",
            Self::RedGreenLr => "red_green_lr",
            Self::RedBlueLr => "red_blue_lr",
            Self::BalancedRedGreenLr => "balanced_red_green_lr",
            Self::BalancedRedBlueLr => "balanced_red_blue_lr",
            Self::BalancedColoredRedBlue => "balanced_colored_red_blue",
        }
    }

    /// Resolve a stable key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }

    /// Chinese display label.
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::StereoPair => "立体图像对（并排）",
            Self::OverUnder => "上下",
            Self::InterlaceUpperLLowerR => "隔行交错 高场在左，低场在右",
            Self::Difference => "差值",
            Self::RedGreenLr => "左红右绿",
            Self::RedBlueLr => "左红右蓝",
            Self::BalancedRedGreenLr => "平衡左红右绿",
            Self::BalancedRedBlueLr => "平衡左红右蓝",
            Self::BalancedColoredRedBlue => "平衡红蓝染色",
        }
    }

    /// English display label.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::StereoPair => "Stereo Pair (Side by Side)",
            Self::OverUnder => "Over Under",
            Self::InterlaceUpperLLowerR => "Interlace Upper L Lower R",
            Self::Difference => "Difference",
            Self::RedGreenLr => "Red Green LR",
            Self::RedBlueLr => "Red Blue LR",
            Self::BalancedRedGreenLr => "Balanced Red Green LR",
            Self::BalancedRedBlueLr => "Balanced Red Blue LR",
            Self::BalancedColoredRedBlue => "Balanced Colored Red Blue",
        }
    }

    const fn code(self) -> u32 {
        match self {
            Self::StereoPair => 1,
            Self::OverUnder => 2,
            Self::InterlaceUpperLLowerR => 3,
            Self::Difference => 4,
            Self::RedGreenLr => 5,
            Self::RedBlueLr => 6,
            Self::BalancedRedGreenLr => 7,
            Self::BalancedRedBlueLr => 8,
            Self::BalancedColoredRedBlue => 9,
        }
    }
}

/// Unit used by the convergence and vertical alignment offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnaglyphStereoUnits {
    /// Offsets are output pixels.
    Pixels,
    /// Offsets are percentages of the common source width/height.
    PercentOfSource,
}

impl AnaglyphStereoUnits {
    /// Stable property key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pixels => "pixels",
            Self::PercentOfSource => "percent_of_source",
        }
    }

    /// Resolve a stable key.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "pixels" => Some(Self::Pixels),
            "percent_of_source" => Some(Self::PercentOfSource),
            _ => None,
        }
    }

    /// Chinese display label for this alignment unit.
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Pixels => "像素",
            Self::PercentOfSource => "源尺寸百分比",
        }
    }

    /// English display label for this alignment unit.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Pixels => "Pixels",
            Self::PercentOfSource => "Percent of Source",
        }
    }
}

/// Validation failures for an anaglyph stereo grade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AnaglyphStereoError {
    #[error("场景融合偏移必须是有限数值")]
    SceneConvergenceNotFinite,
    #[error("场景融合偏移必须在 -32768 到 32768 之间")]
    SceneConvergenceRange,
    #[error("垂直对齐偏移必须是有限数值")]
    VerticalAlignmentNotFinite,
    #[error("垂直对齐偏移必须在 -32768 到 32768 之间")]
    VerticalAlignmentRange,
    #[error("平衡必须是有限数值")]
    BalanceNotFinite,
    #[error("平衡必须在 0 到 50 之间")]
    BalanceRange,
}

/// Validated render parameters for one anaglyph stereo graph node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnaglyphStereoGrade {
    view_mode: AnaglyphStereoViewMode,
    units: AnaglyphStereoUnits,
    swap_left_right: bool,
    scene_convergence: f32,
    vertical_alignment: f32,
    balance: f32,
}

impl AnaglyphStereoGrade {
    /// Validate and construct a grade.
    pub fn new(
        view_mode: AnaglyphStereoViewMode,
        units: AnaglyphStereoUnits,
        swap_left_right: bool,
        scene_convergence: f32,
        vertical_alignment: f32,
        balance: f32,
    ) -> Result<Self, AnaglyphStereoError> {
        if !scene_convergence.is_finite() {
            return Err(AnaglyphStereoError::SceneConvergenceNotFinite);
        }
        if !(-32768.0..=32768.0).contains(&scene_convergence) {
            return Err(AnaglyphStereoError::SceneConvergenceRange);
        }
        if !vertical_alignment.is_finite() {
            return Err(AnaglyphStereoError::VerticalAlignmentNotFinite);
        }
        if !(-32768.0..=32768.0).contains(&vertical_alignment) {
            return Err(AnaglyphStereoError::VerticalAlignmentRange);
        }
        if !balance.is_finite() {
            return Err(AnaglyphStereoError::BalanceNotFinite);
        }
        if !(0.0..=50.0).contains(&balance) {
            return Err(AnaglyphStereoError::BalanceRange);
        }
        Ok(Self {
            view_mode,
            units,
            swap_left_right,
            scene_convergence,
            vertical_alignment,
            balance,
        })
    }

    /// Construct the default grade: side-by-side pair, pixels, no swap, no shift, balance 8.
    pub fn default_grade() -> Self {
        Self {
            view_mode: AnaglyphStereoViewMode::StereoPair,
            units: AnaglyphStereoUnits::Pixels,
            swap_left_right: false,
            scene_convergence: 0.0,
            vertical_alignment: 0.0,
            balance: DEFAULT_BALANCE,
        }
    }

    /// Select the eye composition applied to the stereo pair.
    pub const fn view_mode(self) -> AnaglyphStereoViewMode {
        self.view_mode
    }

    /// Units used for convergence and vertical alignment.
    pub const fn units(self) -> AnaglyphStereoUnits {
        self.units
    }

    /// Whether the input eyes exchange roles before composition.
    pub const fn swap_left_right(self) -> bool {
        self.swap_left_right
    }

    /// Horizontal convergence in the selected units.
    pub const fn scene_convergence(self) -> f32 {
        self.scene_convergence
    }

    /// Vertical correction in the selected units.
    pub const fn vertical_alignment(self) -> f32 {
        self.vertical_alignment
    }

    /// Authored balance between the two views.
    pub const fn balance(self) -> f32 {
        self.balance
    }

    /// Raw grade packed for the GPU uniform block: params and extra.
    ///
    /// params: `[mode_code | swap<<4, scene_convergence, vertical_alignment, 0]`
    /// extra: `[balance, units_code, 0, 0]` (units 0 = pixels, 1 = percent).
    pub fn gpu_controls(self) -> ([f32; 4], [f32; 4]) {
        let code = self.view_mode.code() | if self.swap_left_right { 0x10 } else { 0 };
        let units_code = match self.units {
            AnaglyphStereoUnits::Pixels => 0.0,
            AnaglyphStereoUnits::PercentOfSource => 1.0,
        };
        (
            [
                code as f32,
                self.scene_convergence,
                self.vertical_alignment,
                0.0,
            ],
            [self.balance, units_code, 0.0, 0.0],
        )
    }

    /// Byte-level state for the renderer's op hash.
    pub fn hash_state<H: Hasher>(&self, state: &mut H) {
        177u8.hash(state);
        self.view_mode.code().hash(state);
        match self.units {
            AnaglyphStereoUnits::Pixels => 0u8.hash(state),
            AnaglyphStereoUnits::PercentOfSource => 1u8.hash(state),
        }
        self.swap_left_right.hash(state);
        self.scene_convergence.to_bits().hash(state);
        self.vertical_alignment.to_bits().hash(state);
        self.balance.to_bits().hash(state);
    }
}

/// Read one texel, returning transparent black outside the raster.
fn texel(pixels: &[[f32; 4]], width: i32, height: i32, x: i32, y: i32) -> [f32; 4] {
    if x < 0 || y < 0 || x >= width || y >= height {
        return [0.0; 4];
    }
    pixels[y as usize * width as usize + x as usize]
}

/// Transparent-border bilinear sample at a pixel-centre coordinate.
fn sample_bilinear(
    pixels: &[[f32; 4]],
    width: i32,
    height: i32,
    centre_x: f32,
    centre_y: f32,
) -> [f32; 4] {
    if !centre_x.is_finite()
        || !centre_y.is_finite()
        || centre_x < -0.5
        || centre_y < -0.5
        || centre_x > width as f32 + 0.5
        || centre_y > height as f32 + 0.5
    {
        return [0.0; 4];
    }
    let position_x = centre_x - 0.5;
    let position_y = centre_y - 0.5;
    let origin_x = position_x.floor();
    let origin_y = position_y.floor();
    let fx = position_x - origin_x;
    let fy = position_y - origin_y;
    let origin_x = origin_x as i32;
    let origin_y = origin_y as i32;
    let weights = [
        (1.0 - fx) * (1.0 - fy),
        fx * (1.0 - fy),
        (1.0 - fx) * fy,
        fx * fy,
    ];
    let offsets = [(0, 0), (1, 0), (0, 1), (1, 1)];
    let mut out = [0.0f32; 4];
    for (tap, (ox, oy)) in offsets.into_iter().enumerate() {
        let weight = weights[tap];
        if weight == 0.0 {
            continue;
        }
        let pixel = texel(pixels, width, height, origin_x + ox, origin_y + oy);
        for channel in 0..4 {
            out[channel] += pixel[channel] * weight;
        }
    }
    out
}

const fn luma(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

fn clamp_rgb(rgb: [f32; 3]) -> [f32; 4] {
    [
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
        0.0,
    ]
}

/// Combine logical left and right samples for the non-layout modes.
fn combine(
    logical_left: [f32; 4],
    logical_right: [f32; 4],
    mode: AnaglyphStereoViewMode,
    balance: f32,
) -> [f32; 4] {
    let l = logical_left;
    let r = logical_right;
    let alpha = l[3].max(r[3]);
    let yl = luma([l[0], l[1], l[2]]);
    let yr = luma([r[0], r[1], r[2]]);
    let b = balance / 50.0;
    let rgb = match mode {
        AnaglyphStereoViewMode::StereoPair
        | AnaglyphStereoViewMode::OverUnder
        | AnaglyphStereoViewMode::InterlaceUpperLLowerR => unreachable!(),
        AnaglyphStereoViewMode::Difference => [
            (l[0] - r[0]).abs(),
            (l[1] - r[1]).abs(),
            (l[2] - r[2]).abs(),
        ],
        AnaglyphStereoViewMode::RedGreenLr => [yr, yl, 0.0],
        AnaglyphStereoViewMode::RedBlueLr => [yl, 0.0, yr],
        AnaglyphStereoViewMode::BalancedRedGreenLr => [yr + b * yl, yl + b * yr, 0.0],
        AnaglyphStereoViewMode::BalancedRedBlueLr => [yl + b * yr, 0.0, yr + b * yl],
        AnaglyphStereoViewMode::BalancedColoredRedBlue => {
            [l[0] + b * r[0], r[1] + b * l[1], r[2] + b * l[2]]
        }
    };
    let mut out = clamp_rgb(rgb);
    out[3] = alpha;
    out
}

/// CPU Float32 reference with an explicit cooperative checkpoint.
///
/// `primary` carries the primary view (logical left unless `swap_left_right`);
/// `right_view` is the resolved right auxiliary view. Returns `Ok(false)` when
/// the buffers are inconsistent so the caller can report an unsupported node.
#[allow(clippy::too_many_arguments)]
pub fn apply_anaglyph_stereo_auxiliary_controlled<E>(
    primary: &mut [[f32; 4]],
    width: u32,
    height: u32,
    right_view: AuxiliaryFloatFrame<'_>,
    grade: &AnaglyphStereoGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    let extent = right_view.frame.extent();
    if extent.width() != width
        || extent.height() != height
        || (width as usize).checked_mul(height as usize) != Some(primary.len())
        || right_view.frame.pixels().len() != primary.len()
        || width == 0
        || height == 0
    {
        return Ok(false);
    }
    let aux = right_view.frame.pixels();
    // The output is written in place while later pixels legitimately sample
    // earlier primary pixels (pair layouts, shifted views, swapped handles).
    // Snapshot the primary input first so those reads always see the source.
    let mut source = Vec::new();
    if source.try_reserve_exact(primary.len()).is_err() {
        return Ok(false);
    }
    for chunk in primary.chunks(CHECKPOINT_STRIDE) {
        checkpoint()?;
        source.extend_from_slice(chunk);
    }
    let input: &[[f32; 4]] = &source;
    let width_i = width as i32;
    let height_i = height as i32;
    let mode = grade.view_mode;
    let swap = grade.swap_left_right;
    let shifted = !matches!(
        mode,
        AnaglyphStereoViewMode::StereoPair | AnaglyphStereoViewMode::OverUnder
    );
    let (dx, dy) = if shifted {
        match grade.units {
            AnaglyphStereoUnits::Pixels => (grade.scene_convergence, grade.vertical_alignment),
            AnaglyphStereoUnits::PercentOfSource => (
                grade.scene_convergence * width as f32 / 100.0,
                grade.vertical_alignment * height as f32 / 100.0,
            ),
        }
    } else {
        (0.0, 0.0)
    };
    let balance = grade.balance;

    for y in 0..height_i {
        for x in 0..width_i {
            let index = y as usize * width as usize + x as usize;
            if index.is_multiple_of(CHECKPOINT_STRIDE) {
                checkpoint()?;
            }
            let centre_x = x as f32 + 0.5;
            let centre_y = y as f32 + 0.5;
            let value = match mode {
                AnaglyphStereoViewMode::StereoPair => {
                    let left_width = width_i / 2;
                    if x < left_width {
                        // Pixel-centre coordinates: `u = (x + 0.5) * 2 - 0.5`
                        // in index space, expressed as a centre coordinate.
                        let u = (x as f32 + 0.5) * width_i as f32 / left_width as f32;
                        if swap {
                            sample_bilinear(aux, width_i, height_i, u, centre_y)
                        } else {
                            sample_bilinear(input, width_i, height_i, u, centre_y)
                        }
                    } else {
                        let local_x = x - left_width;
                        let right_width = width_i - left_width;
                        let u = (local_x as f32 + 0.5) * width_i as f32 / right_width as f32;
                        if swap {
                            sample_bilinear(input, width_i, height_i, u, centre_y)
                        } else {
                            sample_bilinear(aux, width_i, height_i, u, centre_y)
                        }
                    }
                }
                AnaglyphStereoViewMode::OverUnder => {
                    let top_height = height_i / 2;
                    if y < top_height {
                        let v = (y as f32 + 0.5) * height_i as f32 / top_height as f32;
                        if swap {
                            sample_bilinear(aux, width_i, height_i, centre_x, v)
                        } else {
                            sample_bilinear(input, width_i, height_i, centre_x, v)
                        }
                    } else {
                        let local_y = y - top_height;
                        let bottom_height = height_i - top_height;
                        let v = (local_y as f32 + 0.5) * height_i as f32 / bottom_height as f32;
                        if swap {
                            sample_bilinear(input, width_i, height_i, centre_x, v)
                        } else {
                            sample_bilinear(aux, width_i, height_i, centre_x, v)
                        }
                    }
                }
                AnaglyphStereoViewMode::InterlaceUpperLLowerR => {
                    let primary_at_p =
                        sample_bilinear(input, width_i, height_i, centre_x, centre_y);
                    let primary_at_shifted =
                        sample_bilinear(input, width_i, height_i, centre_x - dx, centre_y - dy);
                    let aux_at_p = sample_bilinear(aux, width_i, height_i, centre_x, centre_y);
                    let aux_at_shifted =
                        sample_bilinear(aux, width_i, height_i, centre_x - dx, centre_y - dy);
                    let (logical_left, logical_right) = if swap {
                        (aux_at_p, primary_at_shifted)
                    } else {
                        (primary_at_p, aux_at_shifted)
                    };
                    if y % 2 == 0 {
                        logical_left
                    } else {
                        logical_right
                    }
                }
                _ => {
                    let primary_at_p =
                        sample_bilinear(input, width_i, height_i, centre_x, centre_y);
                    let primary_at_shifted =
                        sample_bilinear(input, width_i, height_i, centre_x - dx, centre_y - dy);
                    let aux_at_p = sample_bilinear(aux, width_i, height_i, centre_x, centre_y);
                    let aux_at_shifted =
                        sample_bilinear(aux, width_i, height_i, centre_x - dx, centre_y - dy);
                    let (logical_left, logical_right) = if swap {
                        (aux_at_p, primary_at_shifted)
                    } else {
                        (primary_at_p, aux_at_shifted)
                    };
                    combine(logical_left, logical_right, mode, balance)
                }
            };
            primary[index] = [
                value[0].clamp(0.0, 1.0),
                value[1].clamp(0.0, 1.0),
                value[2].clamp(0.0, 1.0),
                value[3],
            ];
        }
    }
    Ok(true)
}

/// Combine both views into one newly allocated output raster.
///
/// `right` must have the same extent as `left`.
pub fn anaglyph_stereo_frame_f32(
    left: &[[f32; 4]],
    right: &[[f32; 4]],
    width: u32,
    height: u32,
    grade: &AnaglyphStereoGrade,
) -> Option<Vec<[f32; 4]>> {
    if (width as usize).checked_mul(height as usize) != Some(left.len())
        || left.len() != right.len()
    {
        return None;
    }
    let right = right.to_vec();
    let extent = crate::EffectFrameExtent::new(width, height);
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let view = crate::EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &right);
    let mut out = left.to_vec();
    let frame = crate::AuxiliaryFloatFrame::new(view, crate::AuxiliaryPolicy::MATCH_PRIMARY);
    match apply_anaglyph_stereo_auxiliary_controlled::<std::convert::Infallible>(
        &mut out,
        width,
        height,
        frame,
        grade,
        &mut || Ok(()),
    ) {
        Ok(true) => Some(out),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(
        view_mode: AnaglyphStereoViewMode,
        units: AnaglyphStereoUnits,
        swap_left_right: bool,
        scene_convergence: f32,
        vertical_alignment: f32,
        balance: f32,
    ) -> AnaglyphStereoGrade {
        AnaglyphStereoGrade::new(
            view_mode,
            units,
            swap_left_right,
            scene_convergence,
            vertical_alignment,
            balance,
        )
        .expect("valid grade")
    }

    fn frame(
        left: &[[f32; 4]],
        right: &[[f32; 4]],
        width: u32,
        height: u32,
        grade: &AnaglyphStereoGrade,
    ) -> Vec<[f32; 4]> {
        anaglyph_stereo_frame_f32(left, right, width, height, grade).expect("compatible frames")
    }

    fn close(actual: [f32; 4], expected: [f32; 4], what: &str) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                "{what}: channel {channel} actual {actual:?} expected {expected:?}"
            );
        }
    }

    #[test]
    fn interlace_identity_swap_and_selected_alpha() {
        let left = vec![
            [0.90, 0.20, 0.10, 0.25],
            [0.30, 0.60, 0.70, 0.50],
            [0.80, 0.40, 0.20, 0.75],
            [0.10, 0.20, 0.90, 1.00],
            [0.55, 0.35, 0.45, 0.30],
            [0.15, 0.65, 0.85, 0.45],
            [0.95, 0.05, 0.25, 0.80],
            [0.25, 0.75, 0.35, 0.90],
        ];
        let right: Vec<[f32; 4]> = left.iter().map(|p| [p[1], p[2], p[0], 1.0 - p[3]]).collect();
        let base = grade(
            AnaglyphStereoViewMode::InterlaceUpperLLowerR,
            AnaglyphStereoUnits::Pixels,
            false,
            0.0,
            0.0,
            8.0,
        );
        let output = frame(&left, &right, 4, 2, &base);
        for x in 0..4 {
            assert_eq!(output[x], left[x], "even row comes from the left view");
            assert_eq!(
                output[4 + x],
                right[4 + x],
                "odd row comes from the right view"
            );
            assert_eq!(output[x][3], left[x][3], "even row keeps the left alpha");
            assert_eq!(
                output[4 + x][3],
                1.0 - left[4 + x][3],
                "odd row keeps the right alpha"
            );
        }
        let swapped = AnaglyphStereoGrade::new(
            AnaglyphStereoViewMode::InterlaceUpperLLowerR,
            AnaglyphStereoUnits::Pixels,
            true,
            0.0,
            0.0,
            8.0,
        )
        .unwrap();
        let output = frame(&left, &right, 4, 2, &swapped);
        for x in 0..4 {
            assert_eq!(output[x], right[x], "swap exchanges the even-row view");
            assert_eq!(
                output[4 + x],
                left[4 + x],
                "swap exchanges the odd-row view"
            );
        }
        let mut primary = left.clone();
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(4, 2),
            format,
            ImageSampling::UNIT_SQUARE,
            &right,
        );
        let auxiliary = AuxiliaryFloatFrame::new(view, crate::AuxiliaryPolicy::MATCH_PRIMARY);
        assert!(
            apply_anaglyph_stereo_auxiliary_controlled::<std::convert::Infallible>(
                &mut primary,
                4,
                2,
                auxiliary,
                &base,
                &mut || Ok(()),
            )
            .unwrap()
        );
        assert_eq!(primary, frame(&left, &right, 4, 2, &base));
    }

    #[test]
    fn pair_layouts_use_per_half_scale_and_fit_odd_extents() {
        let left4 = vec![
            [0.1, 0.2, 0.3, 0.2],
            [0.5, 0.6, 0.7, 0.4],
            [0.9, 0.8, 0.7, 0.6],
            [0.3, 0.4, 0.5, 0.8],
        ];
        let right4 = vec![
            [0.2, 0.4, 0.6, 0.5],
            [0.1, 0.3, 0.5, 0.5],
            [0.6, 0.4, 0.2, 0.5],
            [0.7, 0.5, 0.3, 0.5],
        ];
        let pair = grade(
            AnaglyphStereoViewMode::StereoPair,
            AnaglyphStereoUnits::Pixels,
            false,
            100.0,
            100.0,
            8.0,
        );
        let output = frame(&left4, &right4, 4, 1, &pair);
        // Even width: both halves cover two output pixels and average a pair.
        let average = |a: [f32; 4], b: [f32; 4]| -> [f32; 4] {
            [
                0.5 * (a[0] + b[0]),
                0.5 * (a[1] + b[1]),
                0.5 * (a[2] + b[2]),
                0.5 * (a[3] + b[3]),
            ]
        };
        close(
            output[0],
            average(left4[0], left4[1]),
            "pair left half first",
        );
        close(
            output[1],
            average(left4[2], left4[3]),
            "pair left half second",
        );
        close(
            output[2],
            average(right4[0], right4[1]),
            "pair right half first",
        );
        close(
            output[3],
            average(right4[2], right4[3]),
            "pair right half second",
        );

        // Odd width 5: left half has 2 outputs, right half has 3, each maps its
        // own width across the source width; edges stay opaque instead of fading.
        let left5: Vec<[f32; 4]> = (0..5).map(|x| [x as f32 / 10.0, 0.2, 0.3, 1.0]).collect();
        let right5: Vec<[f32; 4]> = (0..5).map(|x| [0.5, x as f32 / 10.0, 0.3, 1.0]).collect();
        let output = frame(&left5, &right5, 5, 1, &pair);
        // Left: centres at 0.5*5/2 = 1.25 and 1.5*5/2 = 3.75.
        close(
            output[0],
            [0.25 * 0.0 + 0.75 * 0.1, 0.2, 0.3, 1.0],
            "odd pair left first",
        );
        close(
            output[1],
            [0.75 * 0.3 + 0.25 * 0.4, 0.2, 0.3, 1.0],
            "odd pair left second",
        );
        // Right: centres at 0.5*5/3, 1.5*5/3, 2.5*5/3.
        close(
            output[2],
            [0.5, (2.0 / 3.0) * 0.0 + (1.0 / 3.0) * 0.1, 0.3, 1.0],
            "odd pair right first",
        );
        close(
            output[3],
            [0.5, 0.2, 0.3, 1.0],
            "odd pair right second is a full tap",
        );
        close(
            output[4],
            [0.5, (1.0 / 3.0) * 0.3 + (2.0 / 3.0) * 0.4, 0.3, 1.0],
            "odd pair right last",
        );
        assert_eq!(output[4][3], 1.0, "odd pair right edge does not fade");

        let column: Vec<[f32; 4]> = (0..5).map(|y| [0.2, y as f32 / 10.0, 0.3, 1.0]).collect();
        let other: Vec<[f32; 4]> = (0..5).map(|y| [0.7, 0.1, y as f32 / 10.0, 1.0]).collect();
        let over = grade(
            AnaglyphStereoViewMode::OverUnder,
            AnaglyphStereoUnits::Pixels,
            false,
            -37.0,
            21.0,
            8.0,
        );
        let output = frame(&column, &other, 1, 5, &over);
        close(
            output[0],
            [0.2, 0.25 * 0.0 + 0.75 * 0.1, 0.3, 1.0],
            "over-under top first",
        );
        close(
            output[1],
            [0.2, 0.75 * 0.3 + 0.25 * 0.4, 0.3, 1.0],
            "over-under top second",
        );
        close(
            output[2],
            [0.7, 0.1, (2.0 / 3.0) * 0.0 + (1.0 / 3.0) * 0.1, 1.0],
            "over-under bottom first",
        );
        close(
            output[3],
            [0.7, 0.1, 0.2, 1.0],
            "over-under bottom second is a full tap",
        );
        close(
            output[4],
            [0.7, 0.1, (1.0 / 3.0) * 0.3 + (2.0 / 3.0) * 0.4, 1.0],
            "over-under bottom last",
        );
        assert_eq!(
            output[4][3], 1.0,
            "over-under odd bottom edge does not fade"
        );
        let even_column = vec![
            [0.1, 0.1, 0.1, 1.0],
            [0.3, 0.3, 0.3, 1.0],
            [0.6, 0.6, 0.6, 1.0],
            [0.8, 0.8, 0.8, 1.0],
        ];
        let even_other = vec![
            [0.2, 0.2, 0.2, 0.5],
            [0.4, 0.4, 0.4, 0.5],
            [0.55, 0.55, 0.55, 0.5],
            [0.95, 0.95, 0.95, 0.5],
        ];
        let plain = frame(&even_column, &even_other, 1, 4, &over);
        close(
            plain[0],
            [0.2, 0.2, 0.2, 1.0],
            "even over-under top averages a pair",
        );
        close(
            plain[1],
            [0.7, 0.7, 0.7, 1.0],
            "even over-under top second pair",
        );
        close(
            plain[2],
            [0.3, 0.3, 0.3, 0.5],
            "even over-under bottom averages a pair",
        );
        close(
            plain[3],
            [0.75, 0.75, 0.75, 0.5],
            "even over-under bottom second pair",
        );
        let swapped = AnaglyphStereoGrade::new(
            AnaglyphStereoViewMode::OverUnder,
            AnaglyphStereoUnits::Pixels,
            true,
            -37.0,
            21.0,
            8.0,
        )
        .unwrap();
        let swapped_output = frame(&even_column, &even_other, 1, 4, &swapped);
        for index in 0..2 {
            close(
                swapped_output[index],
                plain[index + 2],
                "swap puts the right view in the top half",
            );
            close(
                swapped_output[index + 2],
                plain[index],
                "swap puts the left view in the bottom half",
            );
        }
    }

    #[test]
    fn shifts_follow_the_logical_right_view_in_pixels_and_percent() {
        let make = |offset: f32| -> Vec<[f32; 4]> {
            (0..16)
                .map(|i| {
                    let x = (i % 4) as f32;
                    let y = (i / 4) as f32;
                    [0.1 + 0.07 * x + 0.11 * y + offset, 0.3, 0.5, 1.0]
                })
                .collect()
        };
        let left = make(0.0);
        let right = make(0.4);
        let diff = |x: usize, y: usize, dx: f32, dy: f32| -> f32 {
            let sx = x as f32 - dx;
            let sy = y as f32 - dy;
            let sampled = if sx < 0.0 || sy < 0.0 || sx >= 4.0 || sy >= 4.0 {
                0.0
            } else {
                right[sy as usize * 4 + sx as usize][0]
            };
            (left[y * 4 + x][0] - sampled).abs()
        };
        let pixels = grade(
            AnaglyphStereoViewMode::Difference,
            AnaglyphStereoUnits::Pixels,
            false,
            2.0,
            1.0,
            8.0,
        );
        let output = frame(&left, &right, 4, 4, &pixels);
        for y in 0..4 {
            for x in 0..4 {
                let expected = diff(x, y, 2.0, 1.0);
                assert!(
                    (output[y * 4 + x][0] - expected).abs() <= 1.0e-6,
                    "pixel ({x},{y}) red {:?} expected {expected}",
                    output[y * 4 + x][0]
                );
            }
        }
        // Out-of-raster right samples stay transparent instead of clamping.
        assert!(
            (output[0][0] - left[0][0]).abs() <= 1.0e-6,
            "top-left right sample is transparent"
        );
        let rational = grade(
            AnaglyphStereoViewMode::Difference,
            AnaglyphStereoUnits::PercentOfSource,
            false,
            50.0,
            25.0,
            8.0,
        );
        let percent_output = frame(&left, &right, 4, 4, &rational);
        let equivalent = grade(
            AnaglyphStereoViewMode::Difference,
            AnaglyphStereoUnits::Pixels,
            false,
            2.0,
            1.0,
            8.0,
        );
        let equal_output = frame(&left, &right, 4, 4, &equivalent);
        for (a, b) in percent_output.iter().zip(&equal_output) {
            close(*a, *b, "percent equals pixel shifts");
        }
        // Swap makes the primary the logical-right view, so the primary samples
        // shift and the right auxiliary stays unshifted.
        let plain_a = make(0.0);
        let plain_b = make(0.3);
        let swapped = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            true,
            1.0,
            0.0,
            8.0,
        );
        let output = frame(&plain_b, &plain_a, 4, 4, &swapped);
        for y in 0..4 {
            for x in 0..4 {
                // L=aux at p, R=primary at p-(1,0).
                let expected_right = if x == 0 {
                    [0.0; 4]
                } else {
                    plain_b[y * 4 + x - 1]
                };
                let expected_left = plain_a[y * 4 + x];
                let expected = [
                    luma([expected_left[0], expected_left[1], expected_left[2]]),
                    0.0,
                    luma([expected_right[0], expected_right[1], expected_right[2]]),
                    1.0,
                ];
                close(
                    output[y * 4 + x],
                    expected,
                    "swap shifts the logical right view",
                );
            }
        }
    }

    #[test]
    fn transparent_border_blending_and_fractional_shift() {
        let left = vec![[0.0, 0.0, 0.0, 0.0]; 5];
        let right = vec![[1.0, 1.0, 1.0, 1.0]; 5];
        let shifted = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            false,
            0.5,
            0.0,
            8.0,
        );
        let output = frame(&left, &right, 5, 1, &shifted);
        close(
            output[0],
            [0.0, 0.0, 0.5, 0.5],
            "fractional shift blends toward transparent at the edge",
        );
        for pixel in &output[1..5] {
            close(
                *pixel,
                [0.0, 0.0, 1.0, 1.0],
                "opaque interior remains fully opaque",
            );
        }
        let vertical = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            false,
            0.0,
            0.5,
            8.0,
        );
        let column: Vec<[f32; 4]> = vec![[0.0, 0.0, 0.0, 0.0]; 4];
        let opaque_column: Vec<[f32; 4]> = vec![[1.0, 1.0, 1.0, 1.0]; 4];
        let output = frame(&column, &opaque_column, 1, 4, &vertical);
        close(
            output[0],
            [0.0, 0.0, 0.5, 0.5],
            "fractional vertical alignment blends at the top edge",
        );
        for pixel in &output[1..4] {
            close(
                *pixel,
                [0.0, 0.0, 1.0, 1.0],
                "opaque vertical interior remains opaque",
            );
        }
        let far = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            false,
            10.0,
            0.0,
            8.0,
        );
        let output = frame(&left, &right, 5, 1, &far);
        for pixel in &output {
            close(
                *pixel,
                [0.0, 0.0, 0.0, 0.0],
                "a fully outside sample is transparent black",
            );
        }
        let positive = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            false,
            2.0,
            0.0,
            8.0,
        );
        let output = frame(&left, &right, 5, 1, &positive);
        assert_eq!(
            output[0],
            [0.0, 0.0, 0.0, 0.0],
            "positive convergence leaves a transparent lead-in"
        );
        assert_eq!(
            output[1],
            [0.0, 0.0, 0.0, 0.0],
            "second lead-in sample stays transparent"
        );
        close(
            output[2],
            [0.0, 0.0, 1.0, 1.0],
            "positive convergence moves the right view right",
        );
        let negative = grade(
            AnaglyphStereoViewMode::RedBlueLr,
            AnaglyphStereoUnits::Pixels,
            false,
            -2.0,
            0.0,
            8.0,
        );
        let output = frame(&left, &right, 5, 1, &negative);
        close(
            output[0],
            [0.0, 0.0, 1.0, 1.0],
            "negative convergence moves the right view left",
        );
        close(
            output[2],
            [0.0, 0.0, 1.0, 1.0],
            "negative convergence moves the right view left",
        );
        assert_eq!(
            output[3],
            [0.0, 0.0, 0.0, 0.0],
            "negative convergence leaves a transparent tail"
        );
        assert_eq!(
            output[4],
            [0.0, 0.0, 0.0, 0.0],
            "negative convergence transparent tail extends"
        );
    }

    #[test]
    fn difference_tints_balanced_formulas_alpha_and_clamping() {
        let left = vec![[0.9, 0.2, 0.1, 0.25]];
        let right = vec![[0.1, 0.8, 0.6, 0.9]];
        let yl = luma([0.9, 0.2, 0.1]);
        let yr = luma([0.1, 0.8, 0.6]);
        let b = 8.0 / 50.0;
        let run = |mode: AnaglyphStereoViewMode, balance: f32| -> [f32; 4] {
            frame(
                &left,
                &right,
                1,
                1,
                &grade(mode, AnaglyphStereoUnits::Pixels, false, 0.0, 0.0, balance),
            )[0]
        };
        close(
            run(AnaglyphStereoViewMode::Difference, 8.0),
            [0.8, 0.6, 0.5, 0.9],
            "absolute difference keeps alpha max",
        );
        close(
            run(AnaglyphStereoViewMode::RedGreenLr, 8.0),
            [yr, yl, 0.0, 0.9],
            "red is right luma, green is left luma",
        );
        close(
            run(AnaglyphStereoViewMode::RedBlueLr, 8.0),
            [yl, 0.0, yr, 0.9],
            "red-blue tint",
        );
        close(
            run(AnaglyphStereoViewMode::BalancedRedGreenLr, 8.0),
            [yr + b * yl, yl + b * yr, 0.0, 0.9],
            "balanced red-green at default balance",
        );
        close(
            run(AnaglyphStereoViewMode::BalancedRedBlueLr, 8.0),
            [yl + b * yr, 0.0, yr + b * yl, 0.9],
            "balanced red-blue at default balance",
        );
        close(
            run(AnaglyphStereoViewMode::BalancedColoredRedBlue, 8.0),
            [0.9 + b * 0.1, 0.8 + b * 0.2, 0.6 + b * 0.1, 0.9],
            "balanced coloured cross-view fusion",
        );
        // Balance zero leaves the plain tinted combinations.
        close(
            run(AnaglyphStereoViewMode::BalancedRedGreenLr, 0.0),
            run(AnaglyphStereoViewMode::RedGreenLr, 0.0),
            "balance zero equals plain red-green",
        );
        close(
            run(AnaglyphStereoViewMode::BalancedRedBlueLr, 0.0),
            run(AnaglyphStereoViewMode::RedBlueLr, 0.0),
            "balance zero equals plain red-blue",
        );
        close(
            run(AnaglyphStereoViewMode::BalancedColoredRedBlue, 0.0),
            [0.9, 0.8, 0.6, 0.9],
            "balance zero keeps the raw cross channels",
        );
        // Balance at its upper bound brightens and clamps to [0, 1].
        let bright_left = vec![[1.0, 0.9, 0.8, 0.2]];
        let bright_right = vec![[1.0, 0.7, 0.6, 0.4]];
        let clamped = frame(
            &bright_left,
            &bright_right,
            1,
            1,
            &grade(
                AnaglyphStereoViewMode::BalancedColoredRedBlue,
                AnaglyphStereoUnits::Pixels,
                false,
                0.0,
                0.0,
                50.0,
            ),
        )[0];
        close(
            clamped,
            [1.0, 1.0, 1.0, 0.4],
            "upper balance clamps rgb and keeps max alpha",
        );
        let default = AnaglyphStereoGrade::default_grade();
        assert_eq!(default.view_mode(), AnaglyphStereoViewMode::StereoPair);
        assert_eq!(default.units(), AnaglyphStereoUnits::Pixels);
        assert!(!default.swap_left_right());
        assert_eq!(default.balance(), 8.0);
    }

    #[test]
    fn invalid_grade_enum_and_extent_rejection() {
        let mode = AnaglyphStereoViewMode::StereoPair;
        let units = AnaglyphStereoUnits::Pixels;
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, f32::NAN, 0.0, 8.0),
            Err(AnaglyphStereoError::SceneConvergenceNotFinite)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, f32::INFINITY, 0.0, 8.0),
            Err(AnaglyphStereoError::SceneConvergenceNotFinite)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 32769.0, 0.0, 8.0),
            Err(AnaglyphStereoError::SceneConvergenceRange)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 0.0, f32::NAN, 8.0),
            Err(AnaglyphStereoError::VerticalAlignmentNotFinite)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 0.0, -32769.0, 8.0),
            Err(AnaglyphStereoError::VerticalAlignmentRange)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 0.0, 0.0, f32::NAN),
            Err(AnaglyphStereoError::BalanceNotFinite)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 0.0, 0.0, 50.1),
            Err(AnaglyphStereoError::BalanceRange)
        );
        assert_eq!(
            AnaglyphStereoGrade::new(mode, units, false, 0.0, 0.0, -0.1),
            Err(AnaglyphStereoError::BalanceRange)
        );
        for mode in AnaglyphStereoViewMode::ALL {
            assert_eq!(AnaglyphStereoViewMode::from_key(mode.key()), Some(mode));
        }
        assert_eq!(AnaglyphStereoViewMode::from_key("10"), None);
        assert_eq!(AnaglyphStereoViewMode::from_key("11"), None);
        assert_eq!(AnaglyphStereoViewMode::from_key("12"), None);
        assert_eq!(AnaglyphStereoViewMode::ALL.len(), 9);
        for units in [
            AnaglyphStereoUnits::Pixels,
            AnaglyphStereoUnits::PercentOfSource,
        ] {
            assert_eq!(AnaglyphStereoUnits::from_key(units.key()), Some(units));
        }
        assert_eq!(AnaglyphStereoUnits::from_key("percent"), None);

        let left = vec![[0.5; 4]; 16];
        let right = vec![[0.25; 4]; 6];
        let family = grade(
            AnaglyphStereoViewMode::Difference,
            AnaglyphStereoUnits::Pixels,
            false,
            0.0,
            0.0,
            8.0,
        );
        assert_eq!(
            anaglyph_stereo_frame_f32(&left, &right[..0], 4, 4, &family),
            None
        );
        assert_eq!(
            anaglyph_stereo_frame_f32(&left[..0], &right, 4, 4, &family),
            None
        );
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(3, 2),
            format,
            ImageSampling::UNIT_SQUARE,
            &right,
        );
        let auxiliary = AuxiliaryFloatFrame::new(view, crate::AuxiliaryPolicy::MATCH_PRIMARY);
        let mut primary = left.clone();
        let accepted = apply_anaglyph_stereo_auxiliary_controlled::<std::convert::Infallible>(
            &mut primary,
            4,
            4,
            auxiliary,
            &family,
            &mut || Ok(()),
        )
        .unwrap();
        assert!(!accepted, "unequal extents must fail closed");
        assert_eq!(
            primary, left,
            "a rejected extent must not mutate the output"
        );
    }
}

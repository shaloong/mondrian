//! Circle and ellipse v2 generator (GEN-09, `builtin.circle_ellipse`).
//!
//! Fresh `builtin.circle_ellipse` nodes carry the additive v2 dialect: two
//! explicit semi-axes (`radius`, `radius_y`), a five-mode Edge menu and an
//! active Contextual Slider. Legacy v1 bags keep [`crate::circle_ellipse`],
//! op hash 94 / shape 95 and fused point kind 38 bit-for-bit; this module owns
//! only the v2 grade and its CPU Float32 kernel. The renderer's fused point
//! pass mirrors the same arithmetic in the `header.x == 64u` WGSL branch.
//!
//! The geometry is a clean-room homothetic ellipse field. `q` is the
//! normalized radial coordinate `sqrt((dx/a)^2 + (dy/b)^2)`, `q_out` and
//! `q_in` are the two homothetic levels chosen by the Edge mode, and the
//! signed distance is measured along the ray from the centre: `rho` for a
//! circle (`a == b`) and `p * (q - q_level)` with `p = rho / q` for an
//! ellipse. This is the declared first-order radial distance for ellipses, not
//! an exact closest-point distance. The fixed anti-alias half-width is 0.5 px;
//! the old numeric v1 edge width survives only in the legacy op.
//!
//! The Contextual Slider is the value of the selected Edge mode. In `none` it
//! is validated but canonicalised to zero before the grade, the uniform and
//! the effect-cache hash, so editing it in solid mode changes neither pixels
//! nor hash. In `edge_radius` and `thickness` it is measured in pixels; in the
//! two `*_radius` modes it is a percentage of the X semi-axis. The mode-4
//! feather widths are likewise percentages of the X semi-axis.

use mondrian_core::BlendMode;

/// Largest accepted centre coordinate, in pixels.
pub const CIRCLE_ELLIPSE_V2_MAX_COORDINATE: f32 = 1_000_000.0;
/// Largest accepted radius magnitude, in pixels.
pub const CIRCLE_ELLIPSE_V2_MAX_RADIUS: f32 = 10_000.0;
/// Largest accepted feather width, in pixels (or percent in mode 4).
pub const CIRCLE_ELLIPSE_V2_MAX_FEATHER: f32 = 10_000.0;
/// Largest accepted value of the Contextual Slider.
pub const CIRCLE_ELLIPSE_V2_MAX_CONTEXT_SLIDER: f32 = 10_000.0;
/// The default centre, in pixels.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_CENTER: [f32; 2] = [128.0, 128.0];
/// The default X semi-axis, in pixels.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS: f32 = 75.0;
/// The default Y semi-axis, in pixels.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS_Y: f32 = 75.0;
/// The default Edge mode.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_EDGE_MODE: CircleEllipseEdgeMode = CircleEllipseEdgeMode::None;
/// The default Contextual Slider value. It is canonicalised to zero in `none`.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_CONTEXT_SLIDER: f32 = 10.0;
/// The default opacity, in percent.
pub const CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY: f32 = 100.0;
/// The fixed anti-alias half-width, in pixels. Both coverage ramps are at
/// least this wide, so the divisions can never be zero.
pub const CIRCLE_ELLIPSE_V2_ANTI_ALIAS_HALF_WIDTH: f32 = 0.5;

/// Rows written between checkpoint callbacks.
const CHECKPOINT_STRIDE: usize = 4_096;

/// The five-item Edge menu, in AE's host menu order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CircleEllipseEdgeMode {
    /// Solid shape inside the base boundary; Contextual Slider is ignored.
    #[default]
    None,
    /// Base boundary is the outer edge; the inner edge is the base ellipse
    /// scaled by `context_slider / radius`.
    EdgeRadius,
    /// Centred ring whose total X-axis thickness is `context_slider` pixels.
    Thickness,
    /// Centred ring whose total X-axis thickness is `context_slider` percent
    /// of the X semi-axis.
    ThicknessRadius,
    /// As [`Self::ThicknessRadius`], with feather widths interpreted as
    /// percentages of the X semi-axis.
    ThicknessFeatherRadius,
}

impl CircleEllipseEdgeMode {
    /// Every option, in menu/serialized order.
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::EdgeRadius,
        Self::Thickness,
        Self::ThicknessRadius,
        Self::ThicknessFeatherRadius,
    ];
    /// The number of menu options.
    pub const COUNT: usize = Self::ALL.len();

    /// The selected option's menu index, packed into `header.z`.
    #[must_use]
    pub const fn index(self) -> u32 {
        match self {
            Self::None => 0,
            Self::EdgeRadius => 1,
            Self::Thickness => 2,
            Self::ThicknessRadius => 3,
            Self::ThicknessFeatherRadius => 4,
        }
    }

    /// The stable serialized enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EdgeRadius => "edge_radius",
            Self::Thickness => "thickness",
            Self::ThicknessRadius => "thickness_radius",
            Self::ThicknessFeatherRadius => "thickness_feather_radius",
        }
    }

    /// Resolves the typed option stored under `key`.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }

    /// The declared fallback caption shown when no translation is available.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::EdgeRadius => "边缘半径",
            Self::Thickness => "厚度",
            Self::ThicknessRadius => "厚度 × 半径",
            Self::ThicknessFeatherRadius => "厚度与羽化 × 半径",
        }
    }

    /// The localization address used by the schema and both catalogs.
    #[must_use]
    pub fn message_id(self) -> String {
        format!("mondrian.effect.circle_ellipse.edge_mode.{}", self.key())
    }
}

/// Why a [`CircleEllipseV2Grade`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CircleEllipseV2Error {
    /// The centre had a non-finite component.
    NonFiniteCenter,
    /// The centre left the documented coordinate range.
    CenterOutOfRange,
    /// The radius was not finite.
    NonFiniteRadius,
    /// The radius left the documented range.
    RadiusOutOfRange,
    /// The Y radius was not finite.
    NonFiniteRadiusY,
    /// The Y radius left the documented range.
    RadiusYOutOfRange,
    /// The Contextual Slider was not finite.
    NonFiniteContextSlider,
    /// The Contextual Slider left the documented range.
    ContextSliderOutOfRange,
    /// The outer feather was not finite.
    NonFiniteFeatherOuter,
    /// The outer feather left the documented range.
    FeatherOuterOutOfRange,
    /// The inner feather was not finite.
    NonFiniteFeatherInner,
    /// The inner feather left the documented range.
    FeatherInnerOutOfRange,
    /// A colour channel was not finite.
    NonFiniteColor,
    /// A colour channel left the documented range.
    ColorOutOfRange,
    /// The opacity was not finite.
    NonFiniteOpacity,
    /// The opacity left the documented range.
    OpacityOutOfRange,
    /// The blend mode is not offered by the authoring schema.
    DissolveUnsupported,
}

impl std::fmt::Display for CircleEllipseV2Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFiniteCenter => formatter.write_str("circle ellipse center must be finite"),
            Self::CenterOutOfRange => formatter.write_str("circle ellipse center is out of range"),
            Self::NonFiniteRadius => formatter.write_str("circle ellipse radius must be finite"),
            Self::RadiusOutOfRange => formatter.write_str("circle ellipse radius is out of range"),
            Self::NonFiniteRadiusY => formatter.write_str("circle ellipse radius_y must be finite"),
            Self::RadiusYOutOfRange => {
                formatter.write_str("circle ellipse radius_y is out of range")
            }
            Self::NonFiniteContextSlider => {
                formatter.write_str("circle ellipse context_slider must be finite")
            }
            Self::ContextSliderOutOfRange => {
                formatter.write_str("circle ellipse context_slider is out of range")
            }
            Self::NonFiniteFeatherOuter => {
                formatter.write_str("circle ellipse feather_outer must be finite")
            }
            Self::FeatherOuterOutOfRange => {
                formatter.write_str("circle ellipse feather_outer is out of range")
            }
            Self::NonFiniteFeatherInner => {
                formatter.write_str("circle ellipse feather_inner must be finite")
            }
            Self::FeatherInnerOutOfRange => {
                formatter.write_str("circle ellipse feather_inner is out of range")
            }
            Self::NonFiniteColor => formatter.write_str("circle ellipse color must be finite"),
            Self::ColorOutOfRange => formatter.write_str("circle ellipse color is out of range"),
            Self::NonFiniteOpacity => formatter.write_str("circle ellipse opacity must be finite"),
            Self::OpacityOutOfRange => {
                formatter.write_str("circle ellipse opacity is out of range")
            }
            Self::DissolveUnsupported => {
                formatter.write_str("circle ellipse does not support dissolve blending")
            }
        }
    }
}

impl std::error::Error for CircleEllipseV2Error {}

/// The uniform cells, in shader order: `(params, color, extra0, extra1)`.
///
/// The uniform header is packed by the renderer from the grade accessors:
/// `[64, blend_mode_index, edge_mode_index, invert]`.
pub type CircleEllipseV2Controls = ([f32; 4], [f32; 4], [f32; 4], [f32; 4]);

/// A validated circle/ellipse v2 generator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CircleEllipseV2Grade {
    center: [f32; 2],
    radius: f32,
    radius_y: f32,
    edge_mode: CircleEllipseEdgeMode,
    context_slider: f32,
    feather_outer: f32,
    feather_inner: f32,
    invert: bool,
    color: [f32; 3],
    opacity: f32,
    blend_mode: BlendMode,
}

/// Normalises a finite value's negative zero to positive zero so the same
/// authored value always hashes and packs identically.
fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

impl CircleEllipseV2Grade {
    /// Validates and builds a v2 grade.
    ///
    /// Radii are validated in `-10000..=10000` and their magnitudes stored, so
    /// `-r` and `+r` are canonical. `context_slider` is validated in
    /// `0..=10000` and canonicalised to zero when `edge_mode` is
    /// [`CircleEllipseEdgeMode::None`]. Feathers remain in the grade for every
    /// mode even when their ramp is narrower than the fixed anti-alias width.
    ///
    /// # Errors
    ///
    /// Returns [`CircleEllipseV2Error`] when a field is non-finite, leaves its
    /// documented range, or asks for dissolve blending.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        center: [f32; 2],
        radius: f32,
        radius_y: f32,
        edge_mode: CircleEllipseEdgeMode,
        context_slider: f32,
        feather_outer: f32,
        feather_inner: f32,
        invert: bool,
        color: [f32; 3],
        opacity: f32,
        blend_mode: BlendMode,
    ) -> Result<Self, CircleEllipseV2Error> {
        if !center[0].is_finite() || !center[1].is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteCenter);
        }
        if center[0].abs() > CIRCLE_ELLIPSE_V2_MAX_COORDINATE
            || center[1].abs() > CIRCLE_ELLIPSE_V2_MAX_COORDINATE
        {
            return Err(CircleEllipseV2Error::CenterOutOfRange);
        }
        if !radius.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteRadius);
        }
        if !(-CIRCLE_ELLIPSE_V2_MAX_RADIUS..=CIRCLE_ELLIPSE_V2_MAX_RADIUS).contains(&radius) {
            return Err(CircleEllipseV2Error::RadiusOutOfRange);
        }
        if !radius_y.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteRadiusY);
        }
        if !(-CIRCLE_ELLIPSE_V2_MAX_RADIUS..=CIRCLE_ELLIPSE_V2_MAX_RADIUS).contains(&radius_y) {
            return Err(CircleEllipseV2Error::RadiusYOutOfRange);
        }
        if !context_slider.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteContextSlider);
        }
        if !(0.0..=CIRCLE_ELLIPSE_V2_MAX_CONTEXT_SLIDER).contains(&context_slider) {
            return Err(CircleEllipseV2Error::ContextSliderOutOfRange);
        }
        if !feather_outer.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteFeatherOuter);
        }
        if !(0.0..=CIRCLE_ELLIPSE_V2_MAX_FEATHER).contains(&feather_outer) {
            return Err(CircleEllipseV2Error::FeatherOuterOutOfRange);
        }
        if !feather_inner.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteFeatherInner);
        }
        if !(0.0..=CIRCLE_ELLIPSE_V2_MAX_FEATHER).contains(&feather_inner) {
            return Err(CircleEllipseV2Error::FeatherInnerOutOfRange);
        }
        if !color[0].is_finite() || !color[1].is_finite() || !color[2].is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteColor);
        }
        if !(0.0..=1.0).contains(&color[0])
            || !(0.0..=1.0).contains(&color[1])
            || !(0.0..=1.0).contains(&color[2])
        {
            return Err(CircleEllipseV2Error::ColorOutOfRange);
        }
        if !opacity.is_finite() {
            return Err(CircleEllipseV2Error::NonFiniteOpacity);
        }
        if !(0.0..=CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY).contains(&opacity) {
            return Err(CircleEllipseV2Error::OpacityOutOfRange);
        }
        if matches!(blend_mode, BlendMode::Dissolve) {
            return Err(CircleEllipseV2Error::DissolveUnsupported);
        }
        let context_slider = if edge_mode == CircleEllipseEdgeMode::None {
            0.0
        } else {
            canonical_zero(context_slider)
        };
        Ok(Self {
            center: [canonical_zero(center[0]), canonical_zero(center[1])],
            radius: radius.abs(),
            radius_y: radius_y.abs(),
            edge_mode,
            context_slider,
            feather_outer: canonical_zero(feather_outer),
            feather_inner: canonical_zero(feather_inner),
            invert,
            color: [
                canonical_zero(color[0]),
                canonical_zero(color[1]),
                canonical_zero(color[2]),
            ],
            opacity: canonical_zero(opacity / CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY),
            blend_mode,
        })
    }

    /// The centre, in pixels.
    #[must_use]
    pub const fn center(self) -> [f32; 2] {
        self.center
    }

    /// The X semi-axis magnitude, in pixels.
    #[must_use]
    pub const fn radius(self) -> f32 {
        self.radius
    }

    /// The Y semi-axis magnitude, in pixels.
    #[must_use]
    pub const fn radius_y(self) -> f32 {
        self.radius_y
    }

    /// The selected Edge mode.
    #[must_use]
    pub const fn edge_mode(self) -> CircleEllipseEdgeMode {
        self.edge_mode
    }

    /// The canonical Contextual Slider value: zero in `none`, otherwise the
    /// authored pixel amount or percentage.
    #[must_use]
    pub const fn context_slider(self) -> f32 {
        self.context_slider
    }

    /// The outer feather width as authored (pixels, or percent in mode 4).
    #[must_use]
    pub const fn feather_outer(self) -> f32 {
        self.feather_outer
    }

    /// The inner feather width as authored (pixels, or percent in mode 4).
    #[must_use]
    pub const fn feather_inner(self) -> f32 {
        self.feather_inner
    }

    /// Whether the inside and outside are swapped.
    #[must_use]
    pub const fn invert(self) -> bool {
        self.invert
    }

    /// The fill colour, straight alpha.
    #[must_use]
    pub const fn color(self) -> [f32; 3] {
        self.color
    }

    /// The opacity as a fraction of one.
    #[must_use]
    pub const fn opacity(self) -> f32 {
        self.opacity
    }

    /// The blend mode used against the incoming pixel.
    #[must_use]
    pub const fn blend_mode(self) -> BlendMode {
        self.blend_mode
    }

    /// The blend-mode index packed into `header.y`.
    #[must_use]
    pub fn blend_mode_index(self) -> u32 {
        crate::glow::blend_mode_index(self.blend_mode)
    }

    /// The Edge-mode index packed into `header.z`.
    #[must_use]
    pub const fn edge_mode_index(self) -> u32 {
        self.edge_mode.index()
    }

    /// Whether the grade paints nothing at all.
    ///
    /// Only the opacity can make the generator an identity. A zero-thickness
    /// ring or a degenerate ellipse is an empty paint: it writes nothing when
    /// not inverted and paints the whole frame when inverted.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.opacity <= 1.0e-6
    }

    /// The four uniform cells, in shader order.
    #[must_use]
    pub fn gpu_controls(self) -> CircleEllipseV2Controls {
        (
            [self.center[0], self.center[1], self.radius, self.radius_y],
            [self.color[0], self.color[1], self.color[2], self.opacity],
            [
                self.context_slider,
                self.feather_outer,
                self.feather_inner,
                0.0,
            ],
            [0.0; 4],
        )
    }

    /// The coverage at a signed radial distance, before inversion.
    fn coverage_from_signed(signed: f32, inside_width: f32, outside_width: f32) -> f32 {
        if signed <= 0.0 {
            0.5 + 0.5 * (-signed / inside_width).clamp(0.0, 1.0)
        } else {
            0.5 * (1.0 - (signed / outside_width).clamp(0.0, 1.0))
        }
    }

    /// The painted coverage at a pixel index, in `0.0..=1.0`.
    ///
    /// This is the CPU mirror of the `header.x == 64u` WGSL branch: the same
    /// operation order, clamp and select forms, and no `hypot`, `pow`, `atan2`
    /// or trigonometry.
    #[must_use]
    pub fn coverage(self, column: u32, row: u32) -> f32 {
        let a = self.radius;
        let b = self.radius_y;
        let c = self.context_slider;
        let dx = (column as f32 + 0.5) - self.center[0];
        let dy = (row as f32 + 0.5) - self.center[1];
        let rho = (dx * dx + dy * dy).sqrt();

        // Two homothetic levels. `q_in == 0` means there is no inner boundary.
        let both_zero = a == 0.0 && b == 0.0;
        let one_zero = a != b && (a == 0.0 || b == 0.0);
        let empty;
        let mut q_out = 1.0_f32;
        let mut q_in = 0.0_f32;
        match self.edge_mode {
            CircleEllipseEdgeMode::None => {
                empty = one_zero;
            }
            CircleEllipseEdgeMode::EdgeRadius => {
                // `c >= a` empties the ring; `c <= 0` is the solid shape.
                empty = both_zero || one_zero || c >= a;
                if !empty && c > 0.0 {
                    q_in = c / a;
                }
            }
            CircleEllipseEdgeMode::Thickness => {
                empty = both_zero || one_zero || c <= 0.0;
                if !empty {
                    q_out = 1.0 + c / (2.0 * a);
                    q_in = (1.0 - c / (2.0 * a)).max(0.0);
                }
            }
            CircleEllipseEdgeMode::ThicknessRadius
            | CircleEllipseEdgeMode::ThicknessFeatherRadius => {
                empty = both_zero || one_zero || c <= 0.0;
                if !empty {
                    q_out = 1.0 + c / 200.0;
                    q_in = (1.0 - c / 200.0).max(0.0);
                }
            }
        }

        // Feathers are pixel widths except in mode 4, where both are
        // percentages of the X semi-axis. Both ramps are at least 0.5 px wide.
        let (feather_outer, feather_inner) =
            if self.edge_mode == CircleEllipseEdgeMode::ThicknessFeatherRadius {
                (
                    self.feather_outer * a / 100.0,
                    self.feather_inner * a / 100.0,
                )
            } else {
                (self.feather_outer, self.feather_inner)
            };
        let inside_width = feather_inner.max(CIRCLE_ELLIPSE_V2_ANTI_ALIAS_HALF_WIDTH);
        let outside_width = feather_outer.max(CIRCLE_ELLIPSE_V2_ANTI_ALIAS_HALF_WIDTH);

        let coverage = if empty {
            0.0
        } else if a == b {
            // Circle path: the v1 arithmetic so a default v2 circle is
            // bit-identical to a v1 default circle (whose edge is 1 px).
            let r_out = q_out * a;
            let r_in = q_in * a;
            let signed = if rho > 0.0 {
                let s_out = rho - r_out;
                if q_in > 0.0 {
                    s_out.max(-(rho - r_in))
                } else {
                    s_out
                }
            } else if q_in > 0.0 {
                q_in * a
            } else {
                -q_out * a
            };
            Self::coverage_from_signed(signed, inside_width, outside_width)
        } else {
            // Ellipse path: homothetic levels measured along the centre ray.
            let qx = dx / a;
            let qy = dy / b;
            let q = (qx * qx + qy * qy).sqrt();
            let signed = if rho > 0.0 {
                let p = rho / q;
                let s_out = p * (q - q_out);
                if q_in > 0.0 {
                    s_out.max(-p * (q - q_in))
                } else {
                    s_out
                }
            } else {
                let m = a.min(b);
                if q_in > 0.0 {
                    q_in * m
                } else {
                    -q_out * m
                }
            };
            Self::coverage_from_signed(signed, inside_width, outside_width)
        };
        if self.invert {
            1.0 - coverage
        } else {
            coverage
        }
    }

    /// Blends the generated colour over `pixel` at a pixel index.
    #[must_use]
    pub fn apply(self, pixel: [f32; 4], column: u32, row: u32) -> [f32; 4] {
        if self.is_identity() {
            return pixel;
        }
        let coverage = self.coverage(column, row);
        let alpha = coverage * self.opacity;
        if alpha <= 0.0 {
            return pixel;
        }
        crate::adjustment::blend_rgba_f32_pixel_seeded(
            pixel,
            [self.color[0], self.color[1], self.color[2], alpha],
            1.0,
            self.blend_mode,
            0,
        )
    }
}

/// The generated colour and coverage at a pixel index.
///
/// Empty pixels are transparent black: the generator contributes no colour
/// where the coverage is zero, so the value is directly usable as a source.
/// Inverted empty geometry has full coverage and therefore returns the fill
/// colour; the coverage still ignores the authored opacity, as in v1.
#[must_use]
pub fn circle_ellipse_v2_pixel(column: u32, row: u32, grade: &CircleEllipseV2Grade) -> [f32; 4] {
    if grade.is_identity() {
        return [0.0; 4];
    }
    let coverage = grade.coverage(column, row);
    if coverage <= 0.0 {
        return [0.0; 4];
    }
    [
        grade.color()[0],
        grade.color()[1],
        grade.color()[2],
        coverage,
    ]
}

/// Applies the v2 generator to a whole frame.
///
/// Returns `false` when `width * height` overflows or the buffer is too short.
#[must_use]
pub fn circle_ellipse_v2_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &CircleEllipseV2Grade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_circle_ellipse_v2_f32_region_controlled(
        pixels,
        0,
        0,
        width,
        height,
        grade,
        &mut checkpoint,
    )
    .unwrap_or(false)
}

/// Applies the v2 generator to a region whose origin is given in frame-absolute
/// pixel coordinates.
///
/// # Errors
///
/// Propagates the first error returned by `checkpoint`, leaving already written
/// chunks in place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_circle_ellipse_v2_f32_region_controlled<E>(
    pixels: &mut [[f32; 4]],
    region_x: usize,
    region_y: usize,
    width: usize,
    height: usize,
    grade: &CircleEllipseV2Grade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if width == 0 || height == 0 || pixels.len() < pixel_count {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    let rows_per_chunk = (CHECKPOINT_STRIDE / width).max(1);
    let mut start = 0usize;
    while start < height {
        checkpoint()?;
        let rows = rows_per_chunk.min(height - start);
        let end = start + rows;
        crate::parallel::for_each_row_band(
            &mut pixels[start * width..end * width],
            width,
            0..rows,
            |first_row, band| {
                for (offset, chunk) in band.chunks_mut(width).enumerate() {
                    let row = (region_y + start + first_row + offset) as u32;
                    for (column, pixel) in chunk.iter_mut().enumerate() {
                        let column = (region_x + column) as u32;
                        *pixel = grade.apply(*pixel, column, row);
                    }
                }
            },
        );
        start = end;
    }
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    const WHITE: [f32; 3] = [1.0, 1.0, 1.0];

    fn frame(width: usize, height: usize) -> Vec<[f32; 4]> {
        vec![[0.0; 4]; width * height]
    }

    /// Named floors for the many geometry cases below.
    #[derive(Clone, Copy)]
    struct Spec {
        center: [f32; 2],
        radius: f32,
        radius_y: f32,
        edge_mode: CircleEllipseEdgeMode,
        context_slider: f32,
        feather_outer: f32,
        feather_inner: f32,
        invert: bool,
        color: [f32; 3],
        opacity: f32,
        blend_mode: BlendMode,
    }

    impl Default for Spec {
        fn default() -> Self {
            Self {
                center: CIRCLE_ELLIPSE_V2_DEFAULT_CENTER,
                radius: CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS,
                radius_y: CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS_Y,
                edge_mode: CIRCLE_ELLIPSE_V2_DEFAULT_EDGE_MODE,
                context_slider: CIRCLE_ELLIPSE_V2_DEFAULT_CONTEXT_SLIDER,
                feather_outer: 0.0,
                feather_inner: 0.0,
                invert: false,
                color: WHITE,
                opacity: CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY,
                blend_mode: BlendMode::Normal,
            }
        }
    }

    impl Spec {
        fn grade(self) -> CircleEllipseV2Grade {
            CircleEllipseV2Grade::new(
                self.center,
                self.radius,
                self.radius_y,
                self.edge_mode,
                self.context_slider,
                self.feather_outer,
                self.feather_inner,
                self.invert,
                self.color,
                self.opacity,
                self.blend_mode,
            )
            .expect("test grade should validate")
        }
    }

    fn circle(radius: f32, edge_mode: CircleEllipseEdgeMode, context_slider: f32) -> Spec {
        Spec {
            center: [0.5, 0.5],
            radius,
            radius_y: radius,
            edge_mode,
            context_slider,
            ..Spec::default()
        }
    }

    fn ellipse(radius: f32, radius_y: f32) -> Spec {
        Spec {
            center: [0.5, 0.5],
            radius,
            radius_y,
            ..Spec::default()
        }
    }

    fn assert_close(actual: f32, expected: f32, tolerance: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: expected {expected}, got {actual}"
        );
    }

    #[test]
    fn defaults_and_controls_match_the_design() {
        assert_eq!(CIRCLE_ELLIPSE_V2_DEFAULT_CENTER, [128.0, 128.0]);
        assert_eq!(CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS, 75.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_DEFAULT_RADIUS_Y, 75.0);
        assert_eq!(
            CIRCLE_ELLIPSE_V2_DEFAULT_EDGE_MODE,
            CircleEllipseEdgeMode::None
        );
        assert_eq!(CIRCLE_ELLIPSE_V2_DEFAULT_CONTEXT_SLIDER, 10.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_DEFAULT_OPACITY, 100.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_ANTI_ALIAS_HALF_WIDTH, 0.5);
        assert_eq!(CIRCLE_ELLIPSE_V2_MAX_COORDINATE, 1_000_000.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_MAX_RADIUS, 10_000.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_MAX_FEATHER, 10_000.0);
        assert_eq!(CIRCLE_ELLIPSE_V2_MAX_CONTEXT_SLIDER, 10_000.0);

        let grade = Spec::default().grade();
        assert_eq!(grade.center(), [128.0, 128.0]);
        assert_eq!(grade.radius(), 75.0);
        assert_eq!(grade.radius_y(), 75.0);
        assert_eq!(grade.edge_mode(), CircleEllipseEdgeMode::None);
        // `none` canonicalises the Contextual Slider to zero.
        assert_eq!(grade.context_slider(), 0.0);
        assert_eq!(grade.feather_outer(), 0.0);
        assert_eq!(grade.feather_inner(), 0.0);
        assert!(!grade.invert());
        assert_eq!(grade.color(), WHITE);
        assert_eq!(grade.opacity(), 1.0);
        assert_eq!(grade.blend_mode(), BlendMode::Normal);
        assert_eq!(grade.blend_mode_index(), 0);
        assert_eq!(grade.edge_mode_index(), 0);
        assert!(!grade.is_identity());
        assert_eq!(
            grade.gpu_controls(),
            (
                [128.0, 128.0, 75.0, 75.0],
                [1.0, 1.0, 1.0, 1.0],
                [0.0, 0.0, 0.0, 0.0],
                [0.0; 4],
            )
        );
        assert_eq!(grade.coverage(128, 128), 1.0);
        assert!((grade.coverage(202, 128) - 0.998_322).abs() <= 1.0e-5);
        assert_eq!(grade.coverage(203, 128), 0.0);

        for (index, mode) in CircleEllipseEdgeMode::ALL.into_iter().enumerate() {
            assert_eq!(mode.index(), index as u32);
            assert_eq!(CircleEllipseEdgeMode::from_key(mode.key()), Some(mode));
            assert_eq!(
                mode.message_id(),
                format!("mondrian.effect.circle_ellipse.edge_mode.{}", mode.key())
            );
            assert!(!mode.display_name().is_empty());
        }
        assert_eq!(CircleEllipseEdgeMode::COUNT, 5);
        assert_eq!(CircleEllipseEdgeMode::from_key("bogus"), None);
    }

    #[test]
    fn default_circle_is_bit_identical_to_the_legacy_default_frame() {
        let legacy = crate::CircleEllipseGrade::new(
            [128.0, 128.0],
            75.0,
            1.0,
            0.0,
            0.0,
            false,
            WHITE,
            100.0,
            BlendMode::Normal,
        )
        .expect("legacy default grade");
        let v2 = Spec::default().grade();
        let mut legacy_pixels = frame(256, 256);
        let mut v2_pixels = frame(256, 256);
        assert!(crate::circle_ellipse_frame_f32(
            &mut legacy_pixels,
            256,
            256,
            &legacy
        ));
        assert!(circle_ellipse_v2_frame_f32(&mut v2_pixels, 256, 256, &v2));
        for row in 0..256u32 {
            for column in 0..256u32 {
                let legacy_coverage = legacy.coverage(column, row);
                let v2_coverage = v2.coverage(column, row);
                assert_eq!(
                    legacy_coverage.to_bits(),
                    v2_coverage.to_bits(),
                    "coverage differs at ({column}, {row})"
                );
            }
        }
        for (left, right) in legacy_pixels.iter().zip(&v2_pixels) {
            for channel in 0..4 {
                assert_eq!(left[channel].to_bits(), right[channel].to_bits());
            }
        }
    }

    #[test]
    fn context_slider_is_canonical_in_none_and_active_in_ring_modes() {
        let default = Spec::default().grade();
        let slid = Spec { context_slider: 9_999.0, ..Spec::default() }.grade();
        assert_eq!(slid.gpu_controls(), default.gpu_controls());
        assert_eq!(slid.context_slider(), 0.0);
        for row in [0u32, 1, 100, 128, 202, 204] {
            assert_eq!(
                slid.coverage(202, row).to_bits(),
                default.coverage(202, row).to_bits()
            );
            assert_eq!(
                slid.coverage(128, row).to_bits(),
                default.coverage(128, row).to_bits()
            );
        }

        // Edge Radius: 8 px and 20 px inner boundaries differ at a 10 px pixel.
        for (mode, low, high, probe) in [
            (CircleEllipseEdgeMode::EdgeRadius, 8.0, 20.0, (10, 0)),
            (CircleEllipseEdgeMode::Thickness, 8.0, 20.0, (36, 0)),
            (CircleEllipseEdgeMode::ThicknessRadius, 10.0, 50.0, (35, 0)),
            (
                CircleEllipseEdgeMode::ThicknessFeatherRadius,
                10.0,
                50.0,
                (35, 0),
            ),
        ] {
            let low_grade = Spec {
                center: [0.5, 0.5],
                radius: 40.0,
                radius_y: 40.0,
                edge_mode: mode,
                context_slider: low,
                ..Spec::default()
            }
            .grade();
            let high_grade = Spec { context_slider: high, ..lower(low_grade, mode) }.grade();
            assert_eq!(low_grade.edge_mode_index(), mode.index());
            assert_eq!(low_grade.gpu_controls().2[0], low);
            assert_eq!(high_grade.gpu_controls().2[0], high);
            assert_ne!(
                low_grade.coverage(probe.0, probe.1).to_bits(),
                high_grade.coverage(probe.0, probe.1).to_bits(),
                "context must be active in {mode:?}"
            );
        }

        fn lower(base: CircleEllipseV2Grade, mode: CircleEllipseEdgeMode) -> Spec {
            Spec {
                center: base.center(),
                radius: base.radius(),
                radius_y: base.radius_y(),
                edge_mode: mode,
                context_slider: 0.0,
                feather_outer: base.feather_outer(),
                feather_inner: base.feather_inner(),
                invert: base.invert(),
                color: base.color(),
                opacity: base.opacity() * 100.0,
                blend_mode: base.blend_mode(),
            }
        }
    }

    #[test]
    fn ellipse_boundary_centre_and_anisotropy() {
        // The constructed diagonal q = 1 pixel: centre (0.5, 0.3), pixel (3, 3)
        // has dx = 3, dy = 3.2 so q = sqrt(0.6^2 + 0.8^2) = 1.
        let diagonal = Spec {
            center: [0.5, 0.3],
            radius: 5.0,
            radius_y: 4.0,
            ..Spec::default()
        }
        .grade();
        assert_close(diagonal.coverage(3, 3), 0.5, 1.0e-5, "diagonal boundary");

        // Axis crossings sit exactly on the base ellipse.
        let axes = ellipse(5.0, 4.0).grade();
        assert_eq!(axes.coverage(5, 0), 0.5);
        assert_eq!(axes.coverage(0, 4), 0.5);
        // The exact centre uses the centre rule and is fully covered.
        let centred = Spec {
            center: [0.5, 0.5],
            radius: 5.0,
            radius_y: 4.0,
            ..Spec::default()
        }
        .grade();
        assert_eq!(centred.coverage(0, 0), 1.0);
        assert_eq!(centred.coverage(20, 20), 0.0);
        // Inside and outside along the X axis behave like the distance to the
        // X semi-axis: dx = 4 gives s = -1 (inside), dx = 6 gives s = +1.
        let wide = ellipse(64.0, 32.0).grade();
        assert_eq!(wide.coverage(63, 0), 1.0);
        assert_eq!(wide.coverage(65, 0), 0.0);

        // Swapping the semi-axes transposes the coverage field.
        let horizontal = ellipse(20.0, 10.0).grade();
        let vertical = ellipse(10.0, 20.0).grade();
        for row in 0..24u32 {
            for column in 0..24u32 {
                assert_eq!(
                    horizontal.coverage(column, row).to_bits(),
                    vertical.coverage(row, column).to_bits(),
                    "anisotropy transpose at ({column}, {row})"
                );
            }
        }
        assert!(horizontal.coverage(10, 0) > vertical.coverage(10, 0));
        assert!(horizontal.coverage(0, 10) < vertical.coverage(0, 10));
    }

    #[test]
    fn circle_rings_use_thickness_and_scaled_modes() {
        // a = 64 and C = 16 give exact binary radii 56 / 72.
        let ring = circle(64.0, CircleEllipseEdgeMode::Thickness, 16.0).grade();
        assert_eq!(ring.coverage(56, 0), 0.5);
        assert_eq!(ring.coverage(72, 0), 0.5);
        assert_eq!(ring.coverage(64, 0), 1.0);
        assert_eq!(ring.coverage(0, 0), 0.0);

        // a = 64, Edge Radius C = 16: outer 64, inner 16.
        let edge = circle(64.0, CircleEllipseEdgeMode::EdgeRadius, 16.0).grade();
        assert_eq!(edge.coverage(64, 0), 0.5);
        assert_eq!(edge.coverage(16, 0), 0.5);
        assert_eq!(edge.coverage(0, 0), 0.0); // centre hole: s = 16 -> outside 0
        assert_eq!(edge.coverage(32, 0), 1.0);

        // Edge Radius with a non-positive slider is the solid disk.
        let solid = circle(64.0, CircleEllipseEdgeMode::EdgeRadius, 0.0).grade();
        assert_eq!(solid.coverage(0, 0), 1.0);
        assert_eq!(solid.coverage(32, 0), 1.0);
        assert_eq!(solid.coverage(64, 0), 0.5);
        assert_eq!(solid.coverage(65, 0), 0.0);

        // Thickness with C >= 2a loses the hole and becomes a larger disk.
        let filled = circle(10.0, CircleEllipseEdgeMode::Thickness, 25.0).grade();
        assert_eq!(filled.coverage(0, 0), 1.0);
        assert_eq!(filled.coverage(22, 0), 1.0);
        assert_eq!(filled.coverage(23, 0), 0.0);

        // Scaled thickness: a = 75, C = 10% -> radii 71.25 and 78.75.
        let scaled = Spec {
            center: [0.5, 0.5],
            radius: 75.0,
            radius_y: 75.0,
            edge_mode: CircleEllipseEdgeMode::ThicknessRadius,
            context_slider: 10.0,
            ..Spec::default()
        }
        .grade();
        assert_close(scaled.coverage(79, 0), 0.25, 1.0e-4, "scaled outer");
        assert_close(scaled.coverage(71, 0), 0.25, 1.0e-4, "scaled inner");
        assert_close(scaled.coverage(78, 0), 1.0, 1.0e-4, "scaled inside");
        assert_close(scaled.coverage(70, 0), 0.0, 1.0e-4, "scaled outside");
        assert_eq!(scaled.edge_mode(), CircleEllipseEdgeMode::ThicknessRadius);

        // The mode-4 geometry equals mode 3; only feather units change.
        let feather_scaled = Spec {
            edge_mode: CircleEllipseEdgeMode::ThicknessFeatherRadius,
            ..Spec {
                center: [0.5, 0.5],
                radius: 75.0,
                radius_y: 75.0,
                edge_mode: CircleEllipseEdgeMode::ThicknessRadius,
                context_slider: 10.0,
                ..Spec::default()
            }
        }
        .grade();
        for column in [0u32, 60, 70, 71, 74, 75, 78, 79, 80, 100] {
            assert_eq!(
                scaled.coverage(column, 0).to_bits(),
                feather_scaled.coverage(column, 0).to_bits()
            );
        }
    }

    #[test]
    fn ellipse_rings_are_homothetic_and_ring_modes_agree() {
        // a = 100, b = 50, C = 20 -> q_out = 1.1, q_in = 0.9.
        let ring = Spec {
            center: [0.5, 0.5],
            radius: 100.0,
            radius_y: 50.0,
            edge_mode: CircleEllipseEdgeMode::Thickness,
            context_slider: 20.0,
            ..Spec::default()
        }
        .grade();
        // q = 1.1 and q = 0.9 along both axes.
        assert_close(ring.coverage(110, 0), 0.5, 1.0e-5, "ellipse outer x");
        assert_close(ring.coverage(0, 55), 0.5, 1.0e-5, "ellipse outer y");
        assert_close(ring.coverage(90, 0), 0.5, 1.0e-5, "ellipse inner x");
        assert_close(ring.coverage(0, 45), 0.5, 1.0e-5, "ellipse inner y");
        // Centre hole: s = q_in * min(a, b) = 0.9 * 50 = 45.
        assert_eq!(ring.coverage(0, 0), 0.0);
        // q = 1.0 is squarely inside the ring.
        assert_eq!(ring.coverage(100, 0), 1.0);
        assert_eq!(ring.coverage(0, 50), 1.0);

        // A diagonal homothetic point: (dx/a)^2 + (dy/b)^2 = 1.21, e.g.
        // dx = 66, dy = 44 gives 0.4356 + 0.7744 = 1.21 -> q = 1.1.
        assert_close(ring.coverage(66, 44), 0.5, 2.0e-5, "diagonal q=1.1");
        // (dx/a)^2 + (dy/b)^2 = 0.81, e.g. dx = 54, dy = 36 -> 0.2916 + 0.5184.
        assert_close(ring.coverage(54, 36), 0.5, 2.0e-5, "diagonal q=0.9");

        // Scaled and edge-radius ellipse modes share the homothetic levels.
        let scaled = Spec {
            edge_mode: CircleEllipseEdgeMode::ThicknessRadius,
            context_slider: 10.0,
            ..ring_spec()
        }
        .grade();
        // q_out = 1.05 -> along X at dx = 105; q_in = 0.95 -> dx = 95.
        assert_close(scaled.coverage(105, 0), 0.5, 2.0e-5, "scaled ellipse outer");
        assert_close(scaled.coverage(95, 0), 0.5, 2.0e-5, "scaled ellipse inner");

        let edge = Spec {
            edge_mode: CircleEllipseEdgeMode::EdgeRadius,
            context_slider: 20.0,
            ..ring_spec()
        }
        .grade();
        // q_out = 1, q_in = C/a = 0.2 -> dx = 20 along X, dy = 10 along Y.
        assert_close(edge.coverage(100, 0), 0.5, 1.0e-5, "edge ellipse outer");
        assert_close(edge.coverage(20, 0), 0.5, 1.0e-5, "edge ellipse inner x");
        assert_close(edge.coverage(0, 10), 0.5, 1.0e-5, "edge ellipse inner y");
        assert_eq!(edge.coverage(0, 0), 0.0);

        fn ring_spec() -> Spec {
            Spec {
                center: [0.5, 0.5],
                radius: 100.0,
                radius_y: 50.0,
                ..Spec::default()
            }
        }
    }

    #[test]
    fn degenerate_and_empty_rules_invert_to_full_coverage() {
        // Solid soft dot for a circle with both axes zero.
        let dot = Spec {
            center: [1.5, 1.5],
            radius: 0.0,
            radius_y: 0.0,
            ..Spec::default()
        }
        .grade();
        assert!(!dot.is_identity());
        assert_eq!(dot.coverage(1, 1), 0.5);
        assert_eq!(dot.coverage(1, 0), 0.0);
        let inverted_dot = Spec {
            invert: true,
            ..Spec {
                center: [1.5, 1.5],
                radius: 0.0,
                radius_y: 0.0,
                ..Spec::default()
            }
        }
        .grade();
        assert_eq!(inverted_dot.coverage(1, 1), 0.5);
        assert_eq!(inverted_dot.coverage(1, 0), 1.0);

        // One zero axis on an ellipse is empty in every mode.
        for mode in CircleEllipseEdgeMode::ALL {
            let empty = Spec {
                center: [10.5, 10.5],
                radius: 10.0,
                radius_y: 0.0,
                edge_mode: mode,
                context_slider: 4.0,
                ..Spec::default()
            }
            .grade();
            assert!(!empty.is_identity());
            assert_eq!(empty.coverage(10, 10), 0.0, "{mode:?} one-zero axis");
            let inverted = Spec {
                invert: true,
                ..Spec {
                    center: [10.5, 10.5],
                    radius: 10.0,
                    radius_y: 0.0,
                    edge_mode: mode,
                    context_slider: 4.0,
                    ..Spec::default()
                }
            }
            .grade();
            assert_eq!(inverted.coverage(10, 10), 1.0, "{mode:?} inverted empty");
            assert_eq!(inverted.coverage(0, 0), 1.0, "{mode:?} full frame");
        }

        // Ring modes with both axes zero are empty; `none` keeps the soft dot.
        for mode in [
            CircleEllipseEdgeMode::EdgeRadius,
            CircleEllipseEdgeMode::Thickness,
            CircleEllipseEdgeMode::ThicknessRadius,
            CircleEllipseEdgeMode::ThicknessFeatherRadius,
        ] {
            let empty = Spec {
                center: [1.5, 1.5],
                radius: 0.0,
                radius_y: 0.0,
                edge_mode: mode,
                context_slider: 4.0,
                ..Spec::default()
            }
            .grade();
            assert_eq!(empty.coverage(1, 1), 0.0, "{mode:?} both zero");
            let inverted = Spec {
                invert: true,
                ..Spec {
                    center: [1.5, 1.5],
                    radius: 0.0,
                    radius_y: 0.0,
                    edge_mode: mode,
                    context_slider: 4.0,
                    ..Spec::default()
                }
            }
            .grade();
            assert_eq!(inverted.coverage(1, 1), 1.0, "{mode:?} inverted both zero");
        }

        // Edge Radius with C >= a is empty; C <= 0 is the solid base ellipse.
        for (radius, radius_y, context) in
            [(10.0, 10.0, 10.0), (10.0, 10.0, 40.0), (10.0, 4.0, 10.0)]
        {
            let empty = Spec {
                center: [0.5, 0.5],
                radius,
                radius_y,
                edge_mode: CircleEllipseEdgeMode::EdgeRadius,
                context_slider: context,
                ..Spec::default()
            }
            .grade();
            assert_eq!(empty.coverage(0, 0), 0.0, "C >= a is empty");
            assert_eq!(empty.coverage(5, 0), 0.0);
            let inverted = Spec {
                invert: true,
                ..Spec {
                    center: [0.5, 0.5],
                    radius,
                    radius_y,
                    edge_mode: CircleEllipseEdgeMode::EdgeRadius,
                    context_slider: context,
                    ..Spec::default()
                }
            }
            .grade();
            assert_eq!(inverted.coverage(0, 0), 1.0);
            assert_eq!(inverted.coverage(50, 50), 1.0);
        }
        let solid_ellipse = Spec {
            center: [0.5, 0.5],
            radius: 20.0,
            radius_y: 10.0,
            edge_mode: CircleEllipseEdgeMode::EdgeRadius,
            context_slider: 0.0,
            ..Spec::default()
        }
        .grade();
        assert_eq!(solid_ellipse.coverage(0, 0), 1.0);
        assert_eq!(solid_ellipse.coverage(20, 0), 0.5);
        assert_eq!(solid_ellipse.coverage(0, 10), 0.5);

        // Zero-context thickness modes are empty, not solid and not identity.
        for mode in [
            CircleEllipseEdgeMode::Thickness,
            CircleEllipseEdgeMode::ThicknessRadius,
            CircleEllipseEdgeMode::ThicknessFeatherRadius,
        ] {
            for (radius, radius_y) in [(20.0, 20.0), (20.0, 10.0)] {
                let empty = Spec {
                    center: [0.5, 0.5],
                    radius,
                    radius_y,
                    edge_mode: mode,
                    context_slider: 0.0,
                    ..Spec::default()
                }
                .grade();
                assert_eq!(empty.coverage(0, 0), 0.0, "{mode:?} C = 0");
                assert_eq!(empty.coverage(5, 0), 0.0, "{mode:?} C = 0");
                let inverted = Spec {
                    invert: true,
                    ..Spec {
                        center: [0.5, 0.5],
                        radius,
                        radius_y,
                        edge_mode: mode,
                        context_slider: 0.0,
                        ..Spec::default()
                    }
                }
                .grade();
                assert_eq!(inverted.coverage(0, 0), 1.0);
                assert_eq!(inverted.coverage(100, 100), 1.0);
            }
        }
    }

    #[test]
    fn feathers_use_fixed_half_pixel_floor_and_scaled_percentages() {
        // Along the X axis of a solid ellipse the signed distance is dx - a.
        let base = ellipse(64.0, 32.0).grade();
        let tiny = Spec {
            feather_outer: 0.25,
            feather_inner: 0.25,
            ..ellipse(64.0, 32.0)
        }
        .grade();
        let pixel_floor = Spec {
            feather_outer: 0.5,
            feather_inner: 0.5,
            ..ellipse(64.0, 32.0)
        }
        .grade();
        for (column, row) in [(63u32, 0u32), (64, 0), (65, 0), (0, 0), (32, 32)] {
            assert_eq!(
                tiny.coverage(column, row).to_bits(),
                base.coverage(column, row).to_bits(),
                "sub-half-pixel feather must behave as 0.5 at ({column}, {row})"
            );
            assert_eq!(
                pixel_floor.coverage(column, row).to_bits(),
                base.coverage(column, row).to_bits()
            );
        }

        // A 2 px outside feather halves the 1 px distance to 0.25; a 4 px
        // inside feather turns a 1 px inside distance into 0.625.
        let outer = Spec { feather_outer: 2.0, ..ellipse(64.0, 32.0) }.grade();
        assert_eq!(outer.coverage(65, 0), 0.25);
        let outer_wide = Spec { feather_outer: 4.0, ..ellipse(64.0, 32.0) }.grade();
        assert_eq!(outer_wide.coverage(65, 0), 0.375);
        let inner = Spec { feather_inner: 2.0, ..ellipse(64.0, 32.0) }.grade();
        assert_eq!(inner.coverage(63, 0), 0.75);
        let inner_wide = Spec { feather_inner: 4.0, ..ellipse(64.0, 32.0) }.grade();
        assert_eq!(inner_wide.coverage(63, 0), 0.625);
        // The opposite ramp is untouched.
        assert_eq!(outer.coverage(63, 0), 1.0);
        assert_eq!(inner.coverage(65, 0), 0.0);

        // Mode 4: a = 50, b = 25, C = 20 -> q_out 1.1, q_in 0.9. Along the X
        // axis the levels sit at dx = 55 and dx = 45, so dx = 56 has s = +1
        // and dx = 48 has s = -3. Mode 4 scales a 10% outer feather to 5 px
        // and a 20% inner feather to 10 px; mode 3 keeps 10 px / 20 px.
        let scaled = Spec {
            center: [0.5, 0.5],
            radius: 50.0,
            radius_y: 25.0,
            edge_mode: CircleEllipseEdgeMode::ThicknessFeatherRadius,
            context_slider: 20.0,
            feather_outer: 10.0,
            feather_inner: 20.0,
            ..Spec::default()
        }
        .grade();
        let pixel = Spec {
            center: [0.5, 0.5],
            radius: 50.0,
            radius_y: 25.0,
            edge_mode: CircleEllipseEdgeMode::ThicknessRadius,
            context_slider: 20.0,
            feather_outer: 10.0,
            feather_inner: 20.0,
            ..Spec::default()
        }
        .grade();
        let scaled_outer = scaled.coverage(56, 0);
        let pixel_outer = pixel.coverage(56, 0);
        assert_close(scaled_outer, 0.5 * (1.0 - 1.0 / 5.0), 1.0e-3, "mode4 outer");
        assert_close(pixel_outer, 0.5 * (1.0 - 1.0 / 10.0), 1.0e-3, "mode3 outer");
        assert!(scaled_outer < pixel_outer);
        assert_close(
            scaled.coverage(48, 0),
            0.5 + 0.5 * (3.0 / 10.0),
            1.0e-3,
            "mode4 inner",
        );
        assert_close(
            pixel.coverage(48, 0),
            0.5 + 0.5 * (3.0 / 20.0),
            1.0e-3,
            "mode3 inner",
        );

        // Large feathers clamp every ramp inside [0, 1] without NaN.
        let huge = Spec {
            feather_outer: CIRCLE_ELLIPSE_V2_MAX_FEATHER,
            feather_inner: CIRCLE_ELLIPSE_V2_MAX_FEATHER,
            ..ellipse(5.0, 4.0)
        }
        .grade();
        for row in 0..12u32 {
            for column in 0..12u32 {
                let coverage = huge.coverage(column, row);
                assert!(coverage.is_finite());
                assert!((0.0..=1.0).contains(&coverage));
            }
        }
    }

    #[test]
    fn invert_is_the_complement_and_opacity_is_the_only_identity() {
        let variants = [
            Spec::default(),
            Spec {
                center: [7.5, 9.5],
                radius: 20.0,
                radius_y: 11.0,
                edge_mode: CircleEllipseEdgeMode::Thickness,
                context_slider: 6.0,
                feather_outer: 3.0,
                feather_inner: 2.0,
                ..Spec::default()
            },
            Spec {
                center: [3.0, 3.0],
                radius: 4.0,
                radius_y: 4.0,
                edge_mode: CircleEllipseEdgeMode::EdgeRadius,
                context_slider: 2.0,
                ..Spec::default()
            },
        ];
        for spec in variants {
            let base = spec.grade();
            let inverted = Spec { invert: true, ..spec }.grade();
            for row in 0..24u32 {
                for column in 0..24u32 {
                    assert_eq!(
                        inverted.coverage(column, row).to_bits(),
                        (1.0 - base.coverage(column, row)).to_bits(),
                        "invert complement at ({column}, {row})"
                    );
                }
            }
        }

        // Empty geometry stays an identity-free paint even under invert.
        let empty = Spec { radius: 10.0, radius_y: 0.0, ..Spec::default() }.grade();
        assert!(!empty.is_identity());
        assert_eq!(empty.coverage(10, 10), 0.0);

        // Opacity <= 1e-6 is the only identity.
        let hidden = Spec { opacity: 0.0, ..Spec::default() }.grade();
        assert!(hidden.is_identity());
        let pixel = [0.1, 0.2, 0.3, 0.4];
        assert_eq!(hidden.apply(pixel, 128, 128), pixel);
        let epsilon = Spec { opacity: 0.000_001, ..Spec::default() }.grade();
        assert!(epsilon.is_identity());
        let mut pixels = frame(8, 8);
        assert!(circle_ellipse_v2_frame_f32(&mut pixels, 8, 8, &hidden));
        assert!(pixels.iter().all(|pixel| *pixel == [0.0; 4]));
        assert_eq!(circle_ellipse_v2_pixel(128, 128, &hidden), [0.0; 4]);
        // A degenerate ellipse with full opacity is not an identity.
        assert!(!Spec { radius: 0.0, radius_y: 0.0, ..Spec::default() }.grade().is_identity());
    }

    #[test]
    fn opacity_colour_pixel_output_and_all_blend_modes_apply() {
        let grade = Spec {
            center: [4.5, 4.5],
            radius: 3.0,
            radius_y: 3.0,
            color: [0.9, 0.6, 0.3],
            opacity: 50.0,
            ..Spec::default()
        }
        .grade();
        let centre = [4u32, 4u32];
        let coverage = grade.coverage(centre[0], centre[1]);
        assert_eq!(coverage, 1.0);
        assert_eq!(
            grade.apply([0.2, 0.3, 0.4, 0.5], centre[0], centre[1]),
            crate::adjustment::blend_rgba_f32_pixel_seeded(
                [0.2, 0.3, 0.4, 0.5],
                [0.9, 0.6, 0.3, 0.5],
                1.0,
                BlendMode::Normal,
                0,
            )
        );
        assert_eq!(
            circle_ellipse_v2_pixel(centre[0], centre[1], &grade),
            [0.9, 0.6, 0.3, 1.0]
        );
        // Coverage ignores the authored opacity in `pixel`, as in v1.
        assert_eq!(circle_ellipse_v2_pixel(7, 4, &grade), [0.9, 0.6, 0.3, 0.5]);

        // Every offered blend mode (all but Dissolve) reaches the shared
        // straight-alpha blend reference with the same arguments.
        let base = [0.2, 0.3, 0.4, 0.5];
        for (key, mode) in crate::fractal_noise::BLEND_MODE_KEYS {
            if mode == BlendMode::Dissolve {
                assert_eq!(
                    CircleEllipseV2Grade::new(
                        [4.5, 4.5],
                        3.0,
                        3.0,
                        CircleEllipseEdgeMode::None,
                        0.0,
                        0.0,
                        0.0,
                        false,
                        [0.9, 0.6, 0.3],
                        100.0,
                        BlendMode::Dissolve
                    )
                    .unwrap_err(),
                    CircleEllipseV2Error::DissolveUnsupported
                );
                continue;
            }
            let blend = Spec {
                center: [4.5, 4.5],
                radius: 3.0,
                radius_y: 3.0,
                color: [0.9, 0.6, 0.3],
                opacity: 60.0,
                blend_mode: mode,
                ..Spec::default()
            }
            .grade();
            assert_eq!(blend.blend_mode(), mode);
            let expected = crate::adjustment::blend_rgba_f32_pixel_seeded(
                base,
                [0.9, 0.6, 0.3, 0.6],
                1.0,
                mode,
                0,
            );
            let actual = blend.apply(base, 4, 4);
            for channel in 0..4 {
                assert_eq!(
                    actual[channel].to_bits(),
                    expected[channel].to_bits(),
                    "{key} channel {channel}"
                );
            }
            // A zero-coverage pixel is left untouched for every mode.
            assert_eq!(blend.apply(base, 0, 0), base, "{key} outside");
        }

        // A partial pixel blends with alpha = coverage * opacity.
        let partial = Spec {
            center: [64.5, 0.5],
            radius: 64.0,
            radius_y: 32.0,
            color: [0.9, 0.6, 0.3],
            opacity: 60.0,
            blend_mode: BlendMode::Multiply,
            ..Spec::default()
        }
        .grade();
        let coverage = partial.coverage(0, 0);
        assert_eq!(coverage, 0.5);
        assert_eq!(
            partial.apply(base, 0, 0),
            crate::adjustment::blend_rgba_f32_pixel_seeded(
                base,
                [0.9, 0.6, 0.3, 0.5 * 0.6],
                1.0,
                BlendMode::Multiply,
                0,
            )
        );
    }

    #[test]
    fn region_offset_and_checkpoints_match_the_full_frame() {
        let grade = Spec {
            center: [24.0, 20.0],
            radius: 12.0,
            radius_y: 8.0,
            edge_mode: CircleEllipseEdgeMode::Thickness,
            context_slider: 5.0,
            feather_outer: 2.0,
            feather_inner: 1.0,
            color: [0.8, 0.6, 0.4],
            opacity: 90.0,
            ..Spec::default()
        }
        .grade();
        let mut full = frame(32, 32);
        assert!(circle_ellipse_v2_frame_f32(&mut full, 32, 32, &grade));
        let mut patch = frame(16, 16);
        let mut checkpoint = || Ok::<(), Infallible>(());
        assert!(apply_circle_ellipse_v2_f32_region_controlled(
            &mut patch,
            8,
            8,
            16,
            16,
            &grade,
            &mut checkpoint
        )
        .expect("the checkpoint never fails"));
        for row in 0..16 {
            for column in 0..16 {
                assert_eq!(patch[row * 16 + column], full[(row + 8) * 32 + column + 8]);
            }
        }
        assert!(patch.iter().any(|pixel| pixel[3] > 0.0));

        // 4096x2 uses one row per chunk: two chunk checkpoints plus the final
        // one. A huge solid circle covers the whole frame.
        let wide = Spec {
            center: [0.5, 0.5],
            radius: 5_000.0,
            radius_y: 5_000.0,
            ..Spec::default()
        }
        .grade();
        let mut pixels = frame(4_096, 2);
        let mut checkpoints = 0usize;
        let mut checkpoint = || {
            checkpoints += 1;
            Ok::<(), Infallible>(())
        };
        assert!(apply_circle_ellipse_v2_f32_region_controlled(
            &mut pixels,
            0,
            0,
            4_096,
            2,
            &wide,
            &mut checkpoint
        )
        .expect("the checkpoint never fails"));
        assert_eq!(checkpoints, 3);
        assert!(pixels.iter().all(|pixel| pixel[3] == 1.0));

        let mut pixels = frame(4_096, 2);
        let mut checkpoints = 0usize;
        let mut abort = || {
            checkpoints += 1;
            if checkpoints == 2 {
                Err("stop")
            } else {
                Ok(())
            }
        };
        let result = apply_circle_ellipse_v2_f32_region_controlled(
            &mut pixels,
            0,
            0,
            4_096,
            2,
            &wide,
            &mut abort,
        );
        assert_eq!(result, Err("stop"));
        assert_eq!(checkpoints, 2);
        assert!(pixels[..4_096].iter().all(|pixel| pixel[3] == 1.0));
        assert!(pixels[4_096..].iter().all(|pixel| *pixel == [0.0; 4]));

        // Bad extents fail closed without touching pixels.
        let mut short = frame(4, 4);
        assert!(!circle_ellipse_v2_frame_f32(&mut short, 5, 5, &grade));
        assert!(!circle_ellipse_v2_frame_f32(&mut short, 4, 0, &grade));
        assert!(short.iter().all(|pixel| *pixel == [0.0; 4]));
        let mut identity_pixels = vec![[0.25; 4]; 4];
        let identity = Spec { opacity: 0.0, ..Spec::default() }.grade();
        assert!(circle_ellipse_v2_frame_f32(
            &mut identity_pixels,
            2,
            2,
            &identity
        ));
        assert!(identity_pixels.iter().all(|pixel| *pixel == [0.25; 4]));
    }

    #[test]
    fn validation_rejects_non_finite_out_of_range_and_accepts_endpoints() {
        use crate::CircleEllipseV2Error as E;
        let good = CircleEllipseV2Grade::new(
            [0.0, 0.0],
            75.0,
            75.0,
            CircleEllipseEdgeMode::None,
            10.0,
            0.0,
            0.0,
            false,
            WHITE,
            100.0,
            BlendMode::Normal,
        );
        assert!(good.is_ok());

        fn attempt(
            center: [f32; 2],
            radius: f32,
            radius_y: f32,
            context_slider: f32,
            feather_outer: f32,
            feather_inner: f32,
            color: [f32; 3],
            opacity: f32,
            blend_mode: BlendMode,
        ) -> Result<CircleEllipseV2Grade, E> {
            CircleEllipseV2Grade::new(
                center,
                radius,
                radius_y,
                CircleEllipseEdgeMode::Thickness,
                context_slider,
                feather_outer,
                feather_inner,
                false,
                color,
                opacity,
                blend_mode,
            )
        }
        let ok = |center: [f32; 2],
                  radius: f32,
                  radius_y: f32,
                  context: f32,
                  fo: f32,
                  fi: f32,
                  color: [f32; 3],
                  opacity: f32| {
            attempt(
                center,
                radius,
                radius_y,
                context,
                fo,
                fi,
                color,
                opacity,
                BlendMode::Normal,
            )
        };

        assert_eq!(
            ok([f32::NAN, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::NonFiniteCenter)
        );
        assert_eq!(
            ok([0.0, f32::INFINITY], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::NonFiniteCenter)
        );
        assert_eq!(
            ok([1_000_001.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::CenterOutOfRange)
        );
        assert_eq!(
            ok([0.0, -1_000_001.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::CenterOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], f32::NAN, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::NonFiniteRadius)
        );
        assert_eq!(
            ok([0.0, 0.0], 10_001.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::RadiusOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], -10_001.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::RadiusOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, f32::NAN, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::NonFiniteRadiusY)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 10_001.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::RadiusYOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, -10_001.0, 0.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::RadiusYOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, f32::NAN, 0.0, 0.0, WHITE, 100.0),
            Err(E::NonFiniteContextSlider)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 10_001.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::ContextSliderOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, -1.0, 0.0, 0.0, WHITE, 100.0),
            Err(E::ContextSliderOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, f32::NAN, 0.0, WHITE, 100.0),
            Err(E::NonFiniteFeatherOuter)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 10_001.0, 0.0, WHITE, 100.0),
            Err(E::FeatherOuterOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, f32::NAN, WHITE, 100.0),
            Err(E::NonFiniteFeatherInner)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 10_001.0, WHITE, 100.0),
            Err(E::FeatherInnerOutOfRange)
        );
        assert_eq!(
            ok(
                [0.0, 0.0],
                1.0,
                1.0,
                0.0,
                0.0,
                0.0,
                [f32::NAN, 0.0, 0.0],
                100.0
            ),
            Err(E::NonFiniteColor)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, [1.1, 0.0, 0.0], 100.0),
            Err(E::ColorOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, [0.0, -0.1, 0.0], 100.0),
            Err(E::ColorOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, f32::NAN),
            Err(E::NonFiniteOpacity)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, 100.001),
            Err(E::OpacityOutOfRange)
        );
        assert_eq!(
            ok([0.0, 0.0], 1.0, 1.0, 0.0, 0.0, 0.0, WHITE, -0.1),
            Err(E::OpacityOutOfRange)
        );
        assert_eq!(
            attempt(
                [0.0, 0.0],
                1.0,
                1.0,
                0.0,
                0.0,
                0.0,
                WHITE,
                100.0,
                BlendMode::Dissolve
            ),
            Err(E::DissolveUnsupported)
        );

        // Inclusive endpoints and canonical negative zero are accepted.
        assert!(ok(
            [1_000_000.0, -1_000_000.0],
            10_000.0,
            -10_000.0,
            10_000.0,
            10_000.0,
            10_000.0,
            [0.0, 1.0, 0.0],
            0.0
        )
        .is_ok());
        let canonical = ok(
            [-0.0, 0.0],
            -0.0,
            -0.0,
            -0.0,
            -0.0,
            -0.0,
            [-0.0, 0.0, 0.0],
            0.0,
        )
        .expect("negative zeros are valid");
        assert_eq!(canonical.center(), [0.0, 0.0]);
        assert_eq!(canonical.radius().to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.radius_y().to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.context_slider().to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.feather_outer().to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.feather_inner().to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.color()[0].to_bits(), 0.0f32.to_bits());
        assert_eq!(canonical.opacity().to_bits(), 0.0f32.to_bits());
        // -r and +r are canonical to the same bits.
        let positive = ok([0.0, 0.0], 12.5, 7.5, 4.0, 1.0, 2.0, WHITE, 50.0).unwrap();
        let negative = ok([0.0, 0.0], -12.5, -7.5, 4.0, 1.0, 2.0, WHITE, 50.0).unwrap();
        assert_eq!(positive, negative);
    }
}

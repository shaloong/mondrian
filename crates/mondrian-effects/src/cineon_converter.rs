//! Cineon converter: moves image data between 10-bit log code values and an
//! internal linear range.
//!
//! Cineon scans store their densities as 10-bit log code values, so a frame that
//! looks washed out on a linear timeline is usually a scan that has not been
//! decoded yet. The converter normalises the authored black and white code
//! values into the unit interval, applies the log curve and lands the result in
//! an internal linear range. The reverse direction encodes a linear frame back
//! into code values, and a third mode maps the two ranges without the log curve
//! so a scan can be checked for black and white alignment.
//!
//! On range decode, a soft shoulder starts below the white point and approaches
//! the internal white asymptotically. A zero width clips at white.
//!
//! The two calibrated modes instead use a pivoted logarithm. Each channel's
//! LAD code is the exposure reference, and its film gamma is the slope of
//! density versus log10 exposure. A clipped shoulder would destroy the
//! inverse, so these modes only limit the 10-bit code, never linear HDR.
//!
//! Every channel is converted on its own and the alpha channel is passed
//! through, so the effect is pixel local and deterministic: two runs over the
//! same frame produce the same bytes.

use thiserror::Error;

/// Documented default of the black point, in 10-bit code values.
pub const CINEON_CONVERTER_DEFAULT_BLACK_POINT: f32 = 95.0;
/// Smallest 10-bit code value accepted for the black point.
pub const CINEON_CONVERTER_MIN_BLACK_POINT: f32 = 0.0;
/// Largest 10-bit code value accepted for the black point.
pub const CINEON_CONVERTER_MAX_BLACK_POINT: f32 = 1023.0;
/// Documented default of the internal black point.
pub const CINEON_CONVERTER_DEFAULT_INTERNAL_BLACK: f32 = 0.0;
/// Documented default of the white point, in 10-bit code values.
pub const CINEON_CONVERTER_DEFAULT_WHITE_POINT: f32 = 685.0;
/// Smallest 10-bit code value accepted for the white point.
pub const CINEON_CONVERTER_MIN_WHITE_POINT: f32 = 0.0;
/// Largest 10-bit code value accepted for the white point.
pub const CINEON_CONVERTER_MAX_WHITE_POINT: f32 = 1023.0;
/// Documented default of the internal white point.
pub const CINEON_CONVERTER_DEFAULT_INTERNAL_WHITE: f32 = 1.0;
/// Smallest accepted gamma.
pub const CINEON_CONVERTER_MIN_GAMMA: f32 = 0.009_995;
/// Largest accepted gamma.
pub const CINEON_CONVERTER_MAX_GAMMA: f32 = 5.0;
/// Documented default of the gamma.
pub const CINEON_CONVERTER_DEFAULT_GAMMA: f32 = 1.7;
/// Smallest accepted highlight filter amount.
pub const CINEON_CONVERTER_MIN_HIGHLIGHT: f32 = 0.0;
/// Largest accepted highlight filter amount.
pub const CINEON_CONVERTER_MAX_HIGHLIGHT: f32 = 150.0;
/// Documented default of the highlight filter amount.
pub const CINEON_CONVERTER_DEFAULT_HIGHLIGHT: f32 = 20.0;

/// The largest 10-bit code value.
const CINEON_CONVERTER_CODE_VALUES: f32 = 1023.0;
/// The smallest gamma that still yields a finite exponent.
const MINIMUM_GAMMA: f32 = 1.0e-3;

/// RGB calibration of a film scan, in channel order. These settings are used
/// only by the two calibrated film conversions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CineonFilmCalibration {
    /// Laboratory aim density reference expressed as a 10-bit code, 0..=1023.
    pub lad: [f32; 3],
    /// Scene-linear middle gray at the reference code, 0.001..=1.
    pub middle_gray: [f32; 3],
    /// Film characteristic slope, 0.1..=5 density units per decade of exposure.
    pub gamma: [f32; 3],
}

impl Default for CineonFilmCalibration {
    fn default() -> Self {
        Self {
            lad: [445.; 3],
            middle_gray: [0.18; 3],
            gamma: [0.6; 3],
        }
    }
}

impl CineonFilmCalibration {
    pub(crate) const LAD_KEYS: [&'static str; 3] = ["red_lad", "green_lad", "blue_lad"];
    pub(crate) const MIDDLE_GRAY_KEYS: [&'static str; 3] =
        ["red_middle_gray", "green_middle_gray", "blue_middle_gray"];
    pub(crate) const GAMMA_KEYS: [&'static str; 3] =
        ["red_film_gamma", "green_film_gamma", "blue_film_gamma"];
    pub(crate) const MIN_GRAY: f32 = 0.001;
    pub(crate) const MIN_GAMMA: f32 = 0.1;
    pub(crate) const MAX_GAMMA: f32 = 5.;
}

/// Both backends use the same frame-constant coefficients. At minimum film
/// gamma even a full 1023-code excursion is below 68 stops in magnitude.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FilmCurve {
    log_gray: [f32; 3],
    stops_per_code: [f32; 3],
}

impl FilmCurve {
    fn new(film: CineonFilmCalibration) -> Self {
        const DENSITY_PER_CODE: f32 = 0.002;
        Self {
            log_gray: film.middle_gray.map(f32::log2),
            stops_per_code: film
                .gamma
                .map(|gamma| DENSITY_PER_CODE * std::f32::consts::LOG2_10 / gamma),
        }
    }
}

/// The direction the converter runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CineonConversion {
    /// Decode 10-bit log code values into the internal linear range.
    LogToLinear,
    /// Encode the internal linear range back into 10-bit log code values.
    LinearToLog,
    /// Map between the two ranges without the log curve.
    LinearToLinear,
    /// Decode a calibrated film scan to positive scene-linear exposures.
    FilmLogToLinear,
    /// Encode exposures to calibrated 10-bit film codes.
    LinearToFilmLog,
}

impl CineonConversion {
    /// The documented default direction.
    pub const DEFAULT: Self = Self::LogToLinear;

    /// Every direction, in menu order.
    pub const ALL: [Self; 5] = [
        Self::LogToLinear,
        Self::LinearToLog,
        Self::LinearToLinear,
        Self::FilmLogToLinear,
        Self::LinearToFilmLog,
    ];

    /// The menu key the schema stores.
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::LogToLinear => "log_to_linear",
            Self::LinearToLog => "linear_to_log",
            Self::LinearToLinear => "linear_to_linear",
            Self::FilmLogToLinear => "film_log_to_linear",
            Self::LinearToFilmLog => "linear_to_film_log",
        }
    }

    /// The compact tag the render op hashes and the shader reads.
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::LogToLinear => 0,
            Self::LinearToLog => 1,
            Self::LinearToLinear => 2,
            Self::FilmLogToLinear => 3,
            Self::LinearToFilmLog => 4,
        }
    }

    /// Resolves a menu key.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|conversion| conversion.as_key() == key)
    }
}

/// Authoring values of the Cineon converter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CineonConverterParameters {
    /// Direction of the conversion.
    pub conversion: CineonConversion,
    /// Black point in 10-bit code values, 0 to 1023.
    pub black_point: f32,
    /// Black point of the internal range, 0 to 1.
    pub internal_black: f32,
    /// White point in 10-bit code values, 0 to 1023.
    pub white_point: f32,
    /// White point of the internal range, 0 to 1.
    pub internal_white: f32,
    /// Gamma of the log curve, 0.009995 to 5.
    pub gamma: f32,
    /// Width of the soft shoulder in 10-bit code values, 0 to 150.
    pub highlight: f32,
    /// Per-channel reference and slope for calibrated film modes.
    pub film: CineonFilmCalibration,
}

impl Default for CineonConverterParameters {
    fn default() -> Self {
        Self {
            conversion: CineonConversion::DEFAULT,
            black_point: CINEON_CONVERTER_DEFAULT_BLACK_POINT,
            internal_black: CINEON_CONVERTER_DEFAULT_INTERNAL_BLACK,
            white_point: CINEON_CONVERTER_DEFAULT_WHITE_POINT,
            internal_white: CINEON_CONVERTER_DEFAULT_INTERNAL_WHITE,
            gamma: CINEON_CONVERTER_DEFAULT_GAMMA,
            highlight: CINEON_CONVERTER_DEFAULT_HIGHLIGHT,
            film: CineonFilmCalibration::default(),
        }
    }
}

/// A parameter value that fell outside its documented range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("cineon_converter.{parameter} must be finite and within its documented range")]
pub struct CineonConverterError {
    parameter: &'static str,
}

impl CineonConverterError {
    /// Name of the offending parameter.
    pub const fn parameter(self) -> &'static str {
        self.parameter
    }
}

/// Validated Cineon converter configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CineonConverterGrade {
    parameters: CineonConverterParameters,
    soft_width: f32,
    film_curve: FilmCurve,
}

impl CineonConverterGrade {
    /// Validates the documented ranges.
    pub fn new(parameters: CineonConverterParameters) -> Result<Self, CineonConverterError> {
        let finite = |parameter: &'static str, value: f32, min: f32, max: f32| {
            if value.is_finite() && value >= min && value <= max {
                Ok(())
            } else {
                Err(CineonConverterError { parameter })
            }
        };
        finite(
            "black_point",
            parameters.black_point,
            CINEON_CONVERTER_MIN_BLACK_POINT,
            CINEON_CONVERTER_MAX_BLACK_POINT,
        )?;
        finite(
            "white_point",
            parameters.white_point,
            CINEON_CONVERTER_MIN_WHITE_POINT,
            CINEON_CONVERTER_MAX_WHITE_POINT,
        )?;
        finite("internal_black", parameters.internal_black, 0.0, 1.0)?;
        finite("internal_white", parameters.internal_white, 0.0, 1.0)?;
        finite(
            "gamma",
            parameters.gamma,
            CINEON_CONVERTER_MIN_GAMMA,
            CINEON_CONVERTER_MAX_GAMMA,
        )?;
        finite(
            "highlight",
            parameters.highlight,
            CINEON_CONVERTER_MIN_HIGHLIGHT,
            CINEON_CONVERTER_MAX_HIGHLIGHT,
        )?;
        let film = parameters.film;
        for channel in 0..3 {
            finite(
                CineonFilmCalibration::LAD_KEYS[channel],
                film.lad[channel],
                0.,
                CINEON_CONVERTER_CODE_VALUES,
            )?;
            finite(
                CineonFilmCalibration::MIDDLE_GRAY_KEYS[channel],
                film.middle_gray[channel],
                CineonFilmCalibration::MIN_GRAY,
                1.,
            )?;
            finite(
                CineonFilmCalibration::GAMMA_KEYS[channel],
                film.gamma[channel],
                CineonFilmCalibration::MIN_GAMMA,
                CineonFilmCalibration::MAX_GAMMA,
            )?;
        }
        let span = parameters.white_point - parameters.black_point;
        // The shoulder starts no lower than the black point. A collapsed
        // code range uses the same hard threshold as the range normalizer.
        let soft_width = if parameters.conversion == CineonConversion::LogToLinear && span > 0.0 {
            (parameters.highlight / span).min(1.0)
        } else {
            0.0
        };
        Ok(Self {
            parameters,
            soft_width,
            film_curve: FilmCurve::new(film),
        })
    }

    /// The documented defaults.
    pub fn documented_defaults() -> Self {
        Self::new(CineonConverterParameters::default()).expect("validated converter defaults")
    }

    /// Borrows the validated parameters.
    pub const fn parameters(&self) -> &CineonConverterParameters {
        &self.parameters
    }

    /// The direction the converter runs in.
    pub const fn conversion(&self) -> CineonConversion {
        self.parameters.conversion
    }

    /// True when the configuration leaves every channel unchanged.
    ///
    /// The decoding direction is the only one that can be an identity: its
    /// defaults move the black and white points, so the documented defaults are
    /// never an identity and the builder always appends a node.
    pub fn is_identity(&self) -> bool {
        self.parameters.conversion == CineonConversion::LogToLinear
            && self.parameters.black_point == CINEON_CONVERTER_MIN_BLACK_POINT
            && self.parameters.white_point == CINEON_CONVERTER_MAX_WHITE_POINT
            && self.parameters.internal_black == 0.0
            && self.parameters.internal_white == 1.0
            && self.parameters.gamma == 1.0
            && self.parameters.highlight == 0.0
    }

    /// Authoring cost of the effect.
    pub const fn cost(&self) -> u8 {
        1
    }

    /// Packs the uniform cells for the fused point shader.
    ///
    /// `params` carries the black point, the white point and the internal range,
    /// all normalised. `extra0` carries gamma, normalised width and direction.
    pub fn gpu_controls(&self) -> ([f32; 4], [f32; 4]) {
        let parameters = &self.parameters;
        (
            [
                parameters.black_point / CINEON_CONVERTER_CODE_VALUES,
                parameters.white_point / CINEON_CONVERTER_CODE_VALUES,
                parameters.internal_black,
                parameters.internal_white,
            ],
            [
                parameters.gamma,
                self.soft_width,
                f32::from(parameters.conversion.as_u8()),
                0.0,
            ],
        )
    }

    /// RGB LAD codes, log2 middle gray and stops per code in extra1..extra3.
    pub fn gpu_film_controls(&self) -> [[f32; 4]; 3] {
        [
            self.parameters.film.lad,
            self.film_curve.log_gray,
            self.film_curve.stops_per_code,
        ]
        .map(|[r, g, b]| [r, g, b, 0.])
    }

    /// Hashes the full authored identity.
    pub(crate) fn hash_state<H: std::hash::Hasher>(&self, state: &mut H) {
        use std::hash::Hash;
        self.parameters.conversion.as_u8().hash(state);
        for value in [
            self.parameters.black_point,
            self.parameters.white_point,
            self.parameters.internal_black,
            self.parameters.internal_white,
            self.parameters.gamma,
            self.parameters.highlight,
        ] {
            value.to_bits().hash(state);
        }
        let film = self.parameters.film;
        for value in film.lad.into_iter().chain(film.middle_gray).chain(film.gamma) {
            value.to_bits().hash(state);
        }
    }
}

/// Normalises `value` into the unit interval between `low` and `high`.
///
/// A collapsed range degenerates into a hard threshold so the result stays
/// finite instead of dividing by zero.
fn normalize_range(value: f32, low: f32, high: f32) -> f32 {
    if high <= low {
        if value < low {
            0.0
        } else {
            1.0
        }
    } else {
        (value - low) / (high - low)
    }
}

/// Above the knee, map distance d to w*d/(w+d). The slope is one at
/// the join. Use the equivalent complement for large values to avoid
/// overflow and the distance form near zero to preserve dark detail.
fn shoulder(value: f32, width: f32) -> f32 {
    let knee = 1.0 - width;
    let distance = value - knee;
    if width <= 0.0 || distance <= 0.0 {
        return value;
    }
    let fraction = width / (width + distance);
    if distance <= width {
        knee + distance * fraction
    } else {
        1.0 - width * fraction
    }
}

/// Converts one channel through the validated grade.
fn converted(value: f32, grade: &CineonConverterGrade, channel: usize) -> f32 {
    let parameters = &grade.parameters;
    let black = parameters.black_point / CINEON_CONVERTER_CODE_VALUES;
    let white = parameters.white_point / CINEON_CONVERTER_CODE_VALUES;
    let internal_black = parameters.internal_black;
    let internal_white = parameters.internal_white;
    let gamma = parameters.gamma.max(MINIMUM_GAMMA);
    match parameters.conversion {
        CineonConversion::LogToLinear => {
            let normalised = normalize_range(value, black, white);
            let normalised = shoulder(normalised, grade.soft_width).clamp(0.0, 1.0);
            let linear = normalised.powf(1.0 / gamma);
            internal_black + linear * (internal_white - internal_black)
        }
        CineonConversion::LinearToLog => {
            let normalised = normalize_range(value, internal_black, internal_white).clamp(0.0, 1.0);
            let encoded = normalised.powf(gamma);
            black + encoded * (white - black)
        }
        CineonConversion::LinearToLinear => {
            let normalised = normalize_range(value, internal_black, internal_white).clamp(0.0, 1.0);
            black + normalised * (white - black)
        }
        CineonConversion::FilmLogToLinear => {
            let code = value.clamp(0., 1.) * CINEON_CONVERTER_CODE_VALUES;
            let delta = code - parameters.film.lad[channel];
            (grade.film_curve.log_gray[channel] + delta * grade.film_curve.stops_per_code[channel])
                .exp2()
        }
        CineonConversion::LinearToFilmLog => {
            // Below every representable exposure (minimum > 1e-24).
            // Floor before log2 so zero and negative values land at code 0.
            let stops = value.max(1e-30).log2() - grade.film_curve.log_gray[channel];
            let code =
                parameters.film.lad[channel] + stops / grade.film_curve.stops_per_code[channel];
            (code / CINEON_CONVERTER_CODE_VALUES).clamp(0., 1.)
        }
    }
}

/// Applies the converter to a straight-alpha scene-linear frame.
pub fn cineon_converter_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &CineonConverterGrade,
) -> bool {
    apply_cineon_converter_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap_or(false)
}

/// Applies the converter, reporting cancellation through `checkpoint`.
pub(crate) fn apply_cineon_converter_f32_controlled<E>(
    working: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &CineonConverterGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(pixel_count) = width.checked_mul(height) else {
        return Ok(false);
    };
    if pixel_count == 0 || working.len() < pixel_count || width == 0 || height == 0 {
        return Ok(false);
    }
    checkpoint()?;

    for chunk in working[..pixel_count].chunks_mut(4_096) {
        checkpoint()?;
        for pixel in chunk {
            // Alpha does not enter the conversion, and a fully transparent
            // pixel still carries a code value worth decoding.
            for (channel, value) in pixel[..3].iter_mut().enumerate() {
                *value = converted(*value, grade, channel);
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(parameters: CineonConverterParameters) -> CineonConverterGrade {
        CineonConverterGrade::new(parameters).expect("valid grade")
    }

    fn flat(width: usize, height: usize, colour: [f32; 4]) -> Vec<[f32; 4]> {
        vec![colour; width * height]
    }

    #[test]
    fn rejects_values_outside_the_documented_ranges() {
        let base = CineonConverterParameters::default();
        for (name, parameters) in [
            (
                "black_point",
                CineonConverterParameters { black_point: 1100.0, ..base },
            ),
            (
                "white_point",
                CineonConverterParameters { white_point: -1.0, ..base },
            ),
            (
                "internal_black",
                CineonConverterParameters { internal_black: 1.5, ..base },
            ),
            (
                "internal_white",
                CineonConverterParameters { internal_white: -0.2, ..base },
            ),
            ("gamma", CineonConverterParameters { gamma: 0.0, ..base }),
            ("gamma", CineonConverterParameters { gamma: 6.0, ..base }),
            (
                "highlight",
                CineonConverterParameters { highlight: 151.0, ..base },
            ),
            (
                "black_point",
                CineonConverterParameters { black_point: f32::NAN, ..base },
            ),
        ] {
            let error = CineonConverterGrade::new(parameters).expect_err(name);
            assert_eq!(error.parameter(), name);
        }
    }

    #[test]
    fn calibrated_film_decodes_lad_and_one_decade_above_without_clipping() {
        let decode = grade(CineonConverterParameters {
            conversion: CineonConversion::FilmLogToLinear,
            ..Default::default()
        });
        let mut pixels = [[445. / 1023., 745. / 1023., 145. / 1023., 0.]];
        assert!(cineon_converter_frame_f32(&mut pixels, 1, 1, &decode));
        for (actual, expected) in pixels[0].into_iter().zip([0.18, 1.8, 0.018, 0.]) {
            assert!((actual - expected).abs() < 1e-6, "{actual} vs {expected}");
        }
        assert!(converted(0., &decode, 0) > 0.);
        assert_eq!(converted(-1., &decode, 0), converted(0., &decode, 0));
        assert_eq!(converted(f32::MAX, &decode, 0), converted(1., &decode, 0));
    }

    #[test]
    fn calibrated_film_inverts_every_code_at_extreme_slopes() {
        let film = CineonFilmCalibration {
            lad: [0., 1023., 482.5],
            middle_gray: [1., 0.001, 0.25],
            gamma: [0.1, 0.1, 5.],
        };
        let decode = grade(CineonConverterParameters {
            conversion: CineonConversion::FilmLogToLinear,
            film,
            ..Default::default()
        });
        let encode = grade(CineonConverterParameters {
            conversion: CineonConversion::LinearToFilmLog,
            film,
            ..Default::default()
        });
        for channel in 0..3 {
            let mut last = 0.;
            for code in 0..=1023 {
                let value = code as f32 / 1023.;
                let exposure = converted(value, &decode, channel);
                assert!(exposure.is_finite() && exposure > last);
                last = exposure;
                let round_trip = converted(exposure, &encode, channel);
                assert!(
                    (value - round_trip).abs() < 1e-6,
                    "{channel} {code} {round_trip}"
                );
            }
            for value in [-f32::MAX, -0.1, 0., f32::MIN_POSITIVE] {
                assert_eq!(converted(value, &encode, channel), 0.);
            }
            assert_eq!(converted(f32::MAX, &encode, channel), 1.);
        }
    }

    #[test]
    fn film_calibration_rejects_invalid_channels_and_leaves_range_modes_unchanged() {
        let valid = CineonFilmCalibration::default();
        for (name, film) in [
            (
                "red_lad",
                CineonFilmCalibration { lad: [1024., 0., 0.], ..valid },
            ),
            (
                "green_middle_gray",
                CineonFilmCalibration { middle_gray: [0.2, 0., 0.3], ..valid },
            ),
            (
                "blue_film_gamma",
                CineonFilmCalibration { gamma: [0.6, 0.4, f32::NAN], ..valid },
            ),
        ] {
            assert_eq!(
                CineonConverterGrade::new(CineonConverterParameters { film, ..Default::default() })
                    .unwrap_err()
                    .parameter(),
                name
            );
        }
        for conversion in [
            CineonConversion::LogToLinear,
            CineonConversion::LinearToLog,
            CineonConversion::LinearToLinear,
        ] {
            let original = CineonConverterParameters { conversion, ..Default::default() };
            let calibrated = CineonConverterParameters {
                film: CineonFilmCalibration {
                    lad: [321., 412., 541.],
                    middle_gray: [0.5; 3],
                    gamma: [2.; 3],
                },
                ..original
            };
            let mut before = [[0.38, 0.65, 0.99, 0.4]];
            let mut after = before;
            assert!(cineon_converter_frame_f32(
                &mut before,
                1,
                1,
                &grade(original)
            ));
            assert!(cineon_converter_frame_f32(
                &mut after,
                1,
                1,
                &grade(calibrated)
            ));
            assert_eq!(before, after);
        }
    }

    #[test]
    fn documented_defaults_are_stable() {
        let grade = CineonConverterGrade::documented_defaults();
        let parameters = grade.parameters();
        assert_eq!(parameters.conversion, CineonConversion::LogToLinear);
        assert_eq!(parameters.black_point, 95.0);
        assert_eq!(parameters.white_point, 685.0);
        assert_eq!(parameters.internal_black, 0.0);
        assert_eq!(parameters.internal_white, 1.0);
        assert_eq!(parameters.gamma, 1.7);
        assert_eq!(parameters.highlight, 20.0);
        assert_eq!(grade.cost(), 1);
        assert!(!grade.is_identity());
    }

    #[test]
    fn menu_keys_round_trip() {
        for (tag, conversion) in CineonConversion::ALL.into_iter().enumerate() {
            assert_eq!(
                CineonConversion::from_key(conversion.as_key()),
                Some(conversion)
            );
            assert_eq!(usize::from(conversion.as_u8()), tag);
        }
        assert_eq!(CineonConversion::from_key("log"), None);
        assert_eq!(
            CineonConversion::from_key("linear_to_linear"),
            Some(CineonConversion::LinearToLinear)
        );
    }

    #[test]
    fn uniform_cells_carry_the_normalised_range() {
        let grade = grade(CineonConverterParameters {
            conversion: CineonConversion::LinearToLog,
            black_point: 0.0,
            white_point: 1023.0,
            internal_black: 0.25,
            internal_white: 0.75,
            gamma: 2.2,
            highlight: 150.0,
            ..Default::default()
        });
        let (params, extra) = grade.gpu_controls();
        assert_eq!(params, [0.0, 1.0, 0.25, 0.75]);
        assert_eq!(extra[0], 2.2);
        assert_eq!(extra[1], 0.0);
        assert_eq!(extra[2], 1.0);
        assert_eq!(extra[3], 0.0);
    }

    #[test]
    fn decoding_maps_the_documented_points_to_the_internal_range() {
        let grade = CineonConverterGrade::documented_defaults();
        assert!((converted(95.0 / 1023.0, &grade, 0) - 0.0).abs() <= 1.0e-6);
        let white = converted(685.0 / 1023.0, &grade, 0);
        let expected = (1.0_f32 - 10.0 / 590.0).powf(1.0 / 1.7);
        assert!((white - expected).abs() <= 1.0e-6, "{white}");
        let mid = converted(400.0 / 1023.0, &grade, 0);
        assert!(mid > 0.0 && mid < 1.0, "{mid}");
    }

    #[test]
    fn decoding_is_monotonic() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut previous = f32::NEG_INFINITY;
        for step in 0..=100 {
            let value = step as f32 / 100.0;
            let decoded = converted(value, &grade, 0);
            assert!(decoded >= previous - 1.0e-6, "{value} -> {decoded}");
            previous = decoded;
        }
    }

    #[test]
    fn zero_width_clips_the_white_point() {
        let parameters = CineonConverterParameters {
            highlight: 0.0,
            ..CineonConverterParameters::default()
        };
        let grade = grade(parameters);
        let clipped = converted(1.0, &grade, 0);
        assert!(clipped <= 1.0);
        assert_eq!(clipped, 1.0);
    }

    #[test]
    fn soft_highlights_reserve_headroom_with_a_smooth_join_and_finite_hdr_tail() {
        let p = CineonConverterParameters {
            black_point: 100.0,
            white_point: 700.0,
            gamma: 1.0,
            highlight: 150.0,
            ..Default::default()
        };
        let soft = grade(p);
        assert_eq!(soft.gpu_controls().1[1], 0.25);
        let decode = |x: f32| converted((100.0 + x * 600.0) / 1023.0, &soft, 0);
        for (x, y) in [
            (-1., 0.),
            (0., 0.),
            (0.25, 0.25),
            (0.75, 0.75),
            (1., 0.875),
            (1.5, 0.9375),
        ] {
            assert!(
                (decode(x) - y).abs() < 2e-6,
                "input {x}, actual {}",
                decode(x)
            );
        }
        assert_eq!(converted(f32::MAX, &soft, 0), 1.);
        let delta = 0.0005;
        for direction in [-1., 1.] {
            let slope = (decode(0.75 + direction * delta) - decode(0.75)) / (direction * delta);
            assert!((slope - 1.).abs() < 0.004, "{slope}");
        }
        let mut prev = 0.0;
        for i in 0..4096 {
            let y = decode(i as f32 / 1024.);
            assert!((prev..=1.).contains(&y));
            prev = y;
        }
        let dimmer = grade(CineonConverterParameters {
            internal_black: 0.2,
            internal_white: 0.7,
            gamma: 2.,
            ..p
        });
        let y = converted(700. / 1023., &dimmer, 0);
        assert!((y - (0.2 + 0.5 * 0.875_f32.sqrt())).abs() < 1e-6);
        let lighter = grade(CineonConverterParameters { highlight: 75., ..p });
        assert!((converted(700. / 1023., &lighter, 0) - 0.9375).abs() < 1e-6);
    }

    #[test]
    fn narrow_ranges_protect_black_and_inactive_modes_keep_the_exact_grade() {
        let p = CineonConverterParameters {
            black_point: 600.,
            white_point: 650.,
            highlight: 150.,
            gamma: 1.,
            ..Default::default()
        };
        let full = grade(p);
        assert_eq!(full.gpu_controls().1[1], 1.);
        assert_eq!(converted(600. / 1023., &full, 0), 0.);
        assert_eq!(converted(650. / 1023., &full, 0), 0.5);
        assert_eq!(shoulder(1e-15, 1.), 1e-15);
        for inactive in [
            CineonConverterParameters { highlight: 0., ..p },
            CineonConverterParameters { white_point: 600., ..p },
            CineonConverterParameters { white_point: 500., ..p },
            CineonConverterParameters { conversion: CineonConversion::LinearToLog, ..p },
            CineonConverterParameters { conversion: CineonConversion::LinearToLinear, ..p },
        ] {
            let inactive = grade(inactive);
            assert_eq!(inactive.gpu_controls().1[1], 0.0);
            assert_eq!(inactive.gpu_controls().1[3], 0.0);
        }
    }

    #[test]
    fn encode_inverts_decode_when_the_shoulder_is_off() {
        let decoding = grade(CineonConverterParameters {
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        let encoding = grade(CineonConverterParameters {
            conversion: CineonConversion::LinearToLog,
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        for step in 0..=20 {
            let value = 95.0 / 1023.0 + step as f32 * (590.0 / 1023.0) / 20.0;
            let linear = converted(value, &decoding, 0);
            let back = converted(linear, &encoding, 0);
            assert!(
                (back - value).abs() <= 2.0e-5,
                "{value} -> {linear} -> {back}"
            );
        }
    }

    #[test]
    fn the_linear_mode_skips_the_log_curve() {
        let linear = grade(CineonConverterParameters {
            conversion: CineonConversion::LinearToLinear,
            black_point: 0.0,
            white_point: 1023.0,
            gamma: 2.2,
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        let log = grade(CineonConverterParameters {
            conversion: CineonConversion::LinearToLog,
            black_point: 0.0,
            white_point: 1023.0,
            gamma: 2.2,
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        assert!((converted(0.25, &linear, 0) - 0.25).abs() <= 1.0e-6);
        assert!((converted(0.25, &log, 0) - 0.25_f32.powf(2.2)).abs() <= 1.0e-6);
    }

    #[test]
    fn collapsed_points_degenerate_to_a_threshold() {
        let grade = grade(CineonConverterParameters {
            black_point: 500.0,
            white_point: 500.0,
            internal_black: 0.0,
            internal_white: 1.0,
            gamma: 1.0,
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        assert_eq!(converted(0.4, &grade, 0), 0.0);
        assert_eq!(converted(0.6, &grade, 0), 1.0);
    }

    #[test]
    fn transparent_pixels_still_decode_their_colour() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut pixels = flat(2, 1, [0.6, 0.6, 0.6, 0.0]);
        assert!(cineon_converter_frame_f32(&mut pixels, 2, 1, &grade));
        assert_eq!(pixels[0][3], 0.0);
        assert!(pixels[0][0] > 0.0);
    }

    #[test]
    fn alpha_is_passed_through() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut pixels = flat(1, 1, [0.4, 0.5, 0.6, 0.25]);
        assert!(!grade.is_identity());
        assert!(cineon_converter_frame_f32(&mut pixels, 1, 1, &grade));
        assert_eq!(pixels[0][3], 0.25);
        assert!(pixels[0][0] > 0.0);
    }

    #[test]
    fn identity_configuration_leaves_the_frame_alone() {
        let grade = grade(CineonConverterParameters {
            black_point: 0.0,
            white_point: 1023.0,
            internal_black: 0.0,
            internal_white: 1.0,
            gamma: 1.0,
            highlight: 0.0,
            ..CineonConverterParameters::default()
        });
        assert!(grade.is_identity());
        let mut pixels = flat(3, 2, [0.1, 0.2, 0.3, 1.0]);
        let expected = pixels.clone();
        assert!(cineon_converter_frame_f32(&mut pixels, 3, 2, &grade));
        for (actual, expected) in pixels.iter().zip(&expected) {
            for channel in 0..4 {
                assert!((actual[channel] - expected[channel]).abs() <= 1.0e-6);
            }
        }
    }

    #[test]
    fn short_and_empty_frames_are_rejected() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut pixels = flat(2, 2, [0.5; 4]);
        assert!(!cineon_converter_frame_f32(&mut pixels, 3, 2, &grade));
        assert!(!cineon_converter_frame_f32(&mut pixels, 0, 2, &grade));
        assert!(!cineon_converter_frame_f32(&mut [], 0, 0, &grade));
    }

    #[test]
    fn the_frame_conversion_is_deterministic() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut first = vec![[0.2, 0.5, 0.9, 1.0], [0.0, 0.3, 0.7, 1.0]];
        let mut second = first.clone();
        assert!(cineon_converter_frame_f32(&mut first, 2, 1, &grade));
        assert!(cineon_converter_frame_f32(&mut second, 2, 1, &grade));
        assert_eq!(first, second);
    }

    #[test]
    fn cancellation_stops_the_conversion() {
        let grade = CineonConverterGrade::documented_defaults();
        let mut pixels = flat(5000, 1, [0.5; 4]);
        let mut calls = 0;
        let outcome =
            apply_cineon_converter_f32_controlled(&mut pixels, 5000, 1, &grade, &mut || {
                calls += 1;
                if calls == 2 {
                    Err("cancelled")
                } else {
                    Ok(())
                }
            });
        assert_eq!(outcome, Err("cancelled"));
    }

    #[test]
    fn each_film_control_contributes_to_the_grade_hash() {
        use std::collections::HashSet;
        use std::hash::{DefaultHasher, Hasher};
        let mut hashes = HashSet::new();
        let mut record = |film| {
            let mut hasher = DefaultHasher::new();
            grade(CineonConverterParameters {
                conversion: CineonConversion::FilmLogToLinear,
                film,
                ..Default::default()
            })
            .hash_state(&mut hasher);
            assert!(hashes.insert(hasher.finish()));
        };
        let base = CineonFilmCalibration::default();
        record(base);
        for channel in 0..3 {
            let mut film = base;
            film.lad[channel] += 1.;
            record(film);
            let mut film = base;
            film.middle_gray[channel] += 0.01;
            record(film);
            let mut film = base;
            film.gamma[channel] += 0.01;
            record(film);
        }
    }

    #[test]
    fn the_hash_separates_directions_and_points() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::Hasher;
        let hash = |parameters: CineonConverterParameters| {
            let mut hasher = DefaultHasher::new();
            grade(parameters).hash_state(&mut hasher);
            hasher.finish()
        };
        let base = hash(CineonConverterParameters::default());
        let direction = hash(CineonConverterParameters {
            conversion: CineonConversion::LinearToLog,
            ..CineonConverterParameters::default()
        });
        let black = hash(CineonConverterParameters {
            black_point: 100.0,
            ..CineonConverterParameters::default()
        });
        let highlight = hash(CineonConverterParameters {
            highlight: 21.0,
            ..CineonConverterParameters::default()
        });
        assert_ne!(base, direction);
        assert_ne!(base, black);
        assert_ne!(base, highlight);
    }
}

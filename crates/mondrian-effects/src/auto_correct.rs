//! Full-frame Float32 automatic color/contrast correction (`builtin.auto_correct`).
//!
//! The CPU reference and GPU implementation first build three quantized
//! histograms over eligible straight-alpha pixels. A second sweep applies
//! per-channel trimmed levels, an optional neutral-midtone balance and a mix with
//! the original. The statistics are quantized but the image arithmetic is not:
//! the continuous Float32 samples are mapped through the selected tone curves.
//! No full-frame scratch plane is allocated.
//!
//! # Bounded temporal window (clean-room v1, not host-equivalent)
//!
//! A nonzero authored `temporal_smoothing` (seconds) selects a bounded,
//! symmetric, deterministic sample window on the owner frame grid; see
//! [`plan_auto_correct_temporal`]. The authored value is a **total** span: for
//! `W > 0`, `radius = max(1, floor(W_us * fps) / 2)`, and at most five exact
//! targets are sampled: current, immediate `-1`/`+1` frames, and the two
//! `±radius` extremes. This is intentionally **not** a contiguous scan of every
//! adjacent frame: only when the resolved radius is at most two frames do the
//! samples cover the contiguous window. A cut between samples that the endpoint
//! histogram score does not reveal is therefore a documented v1 gap.
//!
//! `scene_detection == 0` disables scene reset. A nonzero value is a threshold
//! on the average per-channel 1-Wasserstein / CDF-L1 distance between adjacent
//! selected frames' 256-bin quantized RGB histograms; score `>= threshold`, or
//! either frame having no eligible pixel, cuts the contributing contiguous run
//! around the current frame. The score is a marginal-histogram heuristic, not a
//! spatial, Lab or perceptual model. An empty current frame returns the frame
//! bit-unchanged.
//!
//! Smoothing pools the contributing frames' raw integer histograms and eligible
//! counts exactly and then runs the unchanged static tone derivation and
//! mapping only on the current frame. It does not average pixels, curves or
//! per-frame corrections. Clamped edge targets are deduplicated and keep equal
//! weight; there is no wrap, black fill, extrapolation, reweighting or decay.
//! A frame is never counted twice: the current frame contains the exact output
//! instant `t`, so the `0` shift maps to `t` (not its grid tick). All controls
//! are resolved at the output time; neighbour pixels are the upstream stage
//! entering values at each exact sample time.
//!
//! Every rule above is a clean-room product choice (`I1`-`I9` in the design
//! note), not a claim about any host application's algorithm.

use std::hash::{Hash, Hasher};

use mondrian_core::{
    FramePosition, FrameRounding, PropertyValue, Rational, TimelineTime, TimelineTimeError,
};

/// Lowest authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Highest authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING: f32 = 10.0;
/// Default authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Lowest authored scene-detection value.
pub const AUTO_CORRECT_MIN_SCENE_DETECTION: f32 = 0.0;
/// Highest authored scene-detection value.
pub const AUTO_CORRECT_MAX_SCENE_DETECTION: f32 = 1.0;
/// Default authored scene-detection value.
pub const AUTO_CORRECT_DEFAULT_SCENE_DETECTION: f32 = 0.0;
/// Lowest authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MIN_TRIM_BLACK: f32 = 0.0;
/// Highest authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MAX_TRIM_BLACK: f32 = 10.0;
/// Default authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_DEFAULT_TRIM_BLACK: f32 = 0.1;
/// Lowest authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MIN_TRIM_WHITE: f32 = 0.0;
/// Highest authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MAX_TRIM_WHITE: f32 = 10.0;
/// Default authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_DEFAULT_TRIM_WHITE: f32 = 0.1;
/// Lowest authored neutral-midtone strength.
pub const AUTO_CORRECT_MIN_NEUTRAL_MIDTONES: f32 = 0.0;
/// Highest authored neutral-midtone strength.
pub const AUTO_CORRECT_MAX_NEUTRAL_MIDTONES: f32 = 1.0;
/// Default authored neutral-midtone strength.
pub const AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES: f32 = 0.0;
/// Lowest authored blend percentage: the original contributes nothing.
pub const AUTO_CORRECT_MIN_BLEND_WITH_ORIGINAL: f32 = 0.0;
/// Highest authored blend percentage: the original is returned unchanged.
pub const AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL: f32 = 100.0;
/// Default authored blend percentage: the full corrected result.
pub const AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL: f32 = 0.0;

/// Pixels between cancellation checkpoints while scanning the frame.
const CHECKPOINT_STRIDE: usize = 16_384;

/// Why an [`AutoCorrectGrade`] or its execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AutoCorrectError {
    /// The complete input and its declared grid must agree.
    #[error("auto correct input does not match its raster")]
    InvalidRaster,
    /// A named authored field is not finite.
    #[error("auto correct {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("auto correct {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// Nonzero temporal smoothing needs the bounded temporal window executor;
    /// the static single-frame kernel never invents a window.
    #[error("auto correct temporal smoothing requires the bounded temporal window executor")]
    TemporalWindowRequired,
}

/// Authorable parameters of one `builtin.auto_correct` node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoCorrectGrade {
    metering: Option<crate::face_detection::FaceProfile>,
    temporal_smoothing_seconds: f32,
    scene_detection: f32,
    trim_black: f32,
    trim_white: f32,
    neutral_midtones: f32,
    blend_with_original: f32,
}

impl AutoCorrectGrade {
    /// Builds a grade, validating every authored field but not execution support.
    ///
    /// `temporal_smoothing` and `scene_detection` remain valid authored state.
    /// A nonzero smoothing value is resolved by the bounded temporal builder;
    /// [`Self::execution_admission`] only decides whether the static kernel may
    /// run. Scene detection alone is inert without a window.
    pub fn new(
        temporal_smoothing_seconds: f32,
        scene_detection: f32,
        trim_black: f32,
        trim_white: f32,
        neutral_midtones: f32,
        blend_with_original: f32,
    ) -> Result<Self, AutoCorrectError> {
        Ok(Self {
            metering: None,
            temporal_smoothing_seconds: validate_field(
                temporal_smoothing_seconds,
                "temporal_smoothing",
                AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING,
                AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING,
            )?,
            scene_detection: validate_field(
                scene_detection,
                "scene_detection",
                AUTO_CORRECT_MIN_SCENE_DETECTION,
                AUTO_CORRECT_MAX_SCENE_DETECTION,
            )?,
            trim_black: validate_field(
                trim_black,
                "trim_black",
                AUTO_CORRECT_MIN_TRIM_BLACK,
                AUTO_CORRECT_MAX_TRIM_BLACK,
            )?,
            trim_white: validate_field(
                trim_white,
                "trim_white",
                AUTO_CORRECT_MIN_TRIM_WHITE,
                AUTO_CORRECT_MAX_TRIM_WHITE,
            )?,
            neutral_midtones: validate_field(
                neutral_midtones,
                "neutral_midtones",
                AUTO_CORRECT_MIN_NEUTRAL_MIDTONES,
                AUTO_CORRECT_MAX_NEUTRAL_MIDTONES,
            )?,
            blend_with_original: validate_field(
                blend_with_original,
                "blend_with_original",
                AUTO_CORRECT_MIN_BLEND_WITH_ORIGINAL,
                AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL,
            )?,
        })
    }

    /// Single-frame histogram correction mixed against its input. Keep
    /// the stand-alone defaults authoritative for all histogram settings.
    pub(crate) fn with_strength_percent(strength: f32) -> Result<Self, AutoCorrectError> {
        let strength = validate_field(strength, "auto_balance_strength", 0.0, 100.0)?;
        Ok(Self {
            blend_with_original: 100.0 - strength,
            ..Self::default()
        })
    }

    /// Face priority is a metering policy of Integrated Color's static
    /// auto-levels stage. Standalone and temporal corrections do not set it.
    pub(crate) fn with_face_metering(
        mut self,
        profile: crate::face_detection::FaceProfile,
    ) -> Self {
        self.metering = Some(profile);
        self
    }

    /// The selected detector, or no inference at all for ordinary levels.
    pub const fn face_metering(&self) -> Option<crate::face_detection::FaceProfile> {
        self.metering
    }

    /// The authored temporal smoothing in seconds.
    #[must_use]
    pub const fn temporal_smoothing_seconds(self) -> f32 {
        self.temporal_smoothing_seconds
    }

    /// The authored scene-detection strength.
    #[must_use]
    pub const fn scene_detection(self) -> f32 {
        self.scene_detection
    }

    /// Black trimming as a percentage of eligible pixels.
    #[must_use]
    pub const fn trim_black(self) -> f32 {
        self.trim_black
    }

    /// White trimming as a percentage of eligible pixels.
    #[must_use]
    pub const fn trim_white(self) -> f32 {
        self.trim_white
    }

    /// The neutral-midtone balance strength.
    #[must_use]
    pub const fn neutral_midtones(self) -> f32 {
        self.neutral_midtones
    }

    /// The percentage of the original mixed back into the corrected result.
    #[must_use]
    pub const fn blend_with_original(self) -> f32 {
        self.blend_with_original
    }

    /// Whether this grade is a static identity for every possible input.
    ///
    /// Only a 100% original blend is a universal identity. Other grades may
    /// dynamically leave a particular frame unchanged, but they still need the
    /// operator to examine that frame.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.blend_with_original == AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL
    }

    /// Checks that the static single-frame kernel can execute the authored grade.
    ///
    /// Nonzero temporal smoothing needs the bounded window executor and fails
    /// closed before any identity shortcut or pixel mutation. Scene detection
    /// is only a modifier of a smoothing window: without one it is accepted and
    /// ignored, because there is no history to reset.
    pub fn execution_admission(&self) -> Result<(), AutoCorrectError> {
        if self.temporal_smoothing_seconds != AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING {
            return Err(AutoCorrectError::TemporalWindowRequired);
        }
        Ok(())
    }

    /// Hashes the full authored grade identity, including the controls used by temporal windows.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.temporal_smoothing_seconds.to_bits().hash(state);
        self.scene_detection.to_bits().hash(state);
        self.trim_black.to_bits().hash(state);
        self.trim_white.to_bits().hash(state);
        self.neutral_midtones.to_bits().hash(state);
        self.blend_with_original.to_bits().hash(state);
        if let Some(profile) = self.metering {
            profile.hash(state);
        }
    }
}

impl Default for AutoCorrectGrade {
    fn default() -> Self {
        Self {
            metering: None,
            temporal_smoothing_seconds: AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING,
            scene_detection: AUTO_CORRECT_DEFAULT_SCENE_DETECTION,
            trim_black: AUTO_CORRECT_DEFAULT_TRIM_BLACK,
            trim_white: AUTO_CORRECT_DEFAULT_TRIM_WHITE,
            neutral_midtones: AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES,
            blend_with_original: AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL,
        }
    }
}

impl Hash for AutoCorrectGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

/// Maximum number of exact samples in one Auto Correct temporal window.
pub const AUTO_CORRECT_TEMPORAL_MAX_SAMPLES: usize = 5;

/// Why an Auto Correct temporal window could not be resolved or validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AutoCorrectTemporalPlanError {
    /// The smoothing value is not finite or lies outside its authored domain.
    #[error("auto correct temporal smoothing must be finite and inside its authored range")]
    SmoothingOutOfRange,
    /// The output instant lies outside the owner's half-open frame range.
    #[error("auto correct temporal window time must lie inside the frame range")]
    TimeOutOfRange,
    /// Exact rational grid arithmetic overflowed or received an invalid grid.
    #[error("auto correct temporal window arithmetic failed: {0}")]
    Time(#[from] TimelineTimeError),
    /// The exact shifts do not form a legal bounded window plan.
    #[error("auto correct temporal window plan is invalid: {0}")]
    InvalidPlan(&'static str),
}

/// Resolved exact sample shifts of one bounded Auto Correct temporal window.
///
/// `shifts[..len]` is strictly ascending, contains exactly one zero (the
/// current-frame slot) and has length `1..=5`. The shifts are relative to the
/// output instant and already encode clamping to the owner frame range, so the
/// same plan is self-contained for program projection and hashing. Only the
/// checked planner or [`Self::new`] can construct a valid plan.
#[derive(Clone, Copy, Debug)]
pub struct AutoCorrectTemporalPlan {
    shifts: [TimelineTime; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    len: u8,
}

impl PartialEq for AutoCorrectTemporalPlan {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.shifts() == other.shifts()
    }
}

impl Eq for AutoCorrectTemporalPlan {}

impl AutoCorrectTemporalPlan {
    /// Validate exact shifts into a bounded plan.
    ///
    /// Rejects an empty or oversized list, non-increasing or duplicate shifts,
    /// and anything other than exactly one zero shift.
    pub fn new(
        shifts: [TimelineTime; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
        len: u8,
    ) -> Result<Self, AutoCorrectTemporalPlanError> {
        let plan = Self { shifts, len };
        plan.validate()?;
        Ok(plan)
    }

    /// Number of selected samples (`1..=5`).
    #[must_use]
    pub const fn len(self) -> u8 {
        self.len
    }

    /// Whether the plan has no samples. A validated plan always has at least one.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Chronological sample shifts relative to the output instant.
    #[must_use]
    pub fn shifts(&self) -> &[TimelineTime] {
        &self.shifts[..usize::from(self.len)]
    }

    /// Validate the length, strict ordering and exactly-one-zero rule.
    pub fn validate(&self) -> Result<(), AutoCorrectTemporalPlanError> {
        let len = usize::from(self.len);
        if !(1..=AUTO_CORRECT_TEMPORAL_MAX_SAMPLES).contains(&len) {
            return Err(AutoCorrectTemporalPlanError::InvalidPlan(
                "length must be between one and five samples",
            ));
        }
        let mut previous = None;
        let mut zero_count = 0_usize;
        for shift in &self.shifts[..len] {
            if let Some(previous) = previous
                && *shift <= previous
            {
                return Err(AutoCorrectTemporalPlanError::InvalidPlan(
                    "sample shifts must be strictly increasing and distinct",
                ));
            }
            if shift.is_zero() {
                zero_count += 1;
            }
            previous = Some(*shift);
        }
        if zero_count != 1 {
            return Err(AutoCorrectTemporalPlanError::InvalidPlan(
                "sample shifts must contain exactly one current-frame zero",
            ));
        }
        Ok(())
    }

    /// Index of the current-frame (zero) slot in the plan.
    #[must_use]
    pub fn current_index(&self) -> Option<usize> {
        self.shifts().iter().position(|shift| shift.is_zero())
    }

    /// Hash the canonical exact window identity.
    ///
    /// The hash covers the sample count and every resolved exact shift
    /// numerator/denominator. It does not include the owner duration: the
    /// shifts already encode clamping, so equal resolved windows are equal
    /// operation identities.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.len.hash(state);
        for shift in self.shifts() {
            shift.numerator().hash(state);
            shift.denominator().hash(state);
        }
    }
}

/// Bypass validation to exercise fail-closed malformed-plan handling in tests.
#[cfg(test)]
pub(crate) fn auto_correct_temporal_plan_for_test(
    shifts: [TimelineTime; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    len: u8,
) -> AutoCorrectTemporalPlan {
    AutoCorrectTemporalPlan { shifts, len }
}

/// Resolve the bounded symmetric Auto Correct window on the owner frame grid.
///
/// The grid is anchored at `frame.available_range().start`; `time` must lie in
/// the half-open available range. The authored smoothing value is the total
/// symmetric span `W`:
///
/// ```text
/// now   = floor((t - start) * fps)
/// last  = ceil(duration * fps) - 1
/// total = floor(quantized_microseconds(W) * fps)
/// radius = if W == 0 { 0 } else { max(1, total / 2) }
/// ```
///
/// The targets are the current frame, immediate `-1`/`+1` neighbours and the
/// `±radius` extremes (for `radius == 0` only the current frame). Targets are
/// clamped to `0..=last`, mapped to exact grid instants anchored at the range
/// start, and deduplicated. The frame containing `t` always contributes at `t`
/// itself. There is no wrap, black fill, extrapolation, odd-frame rounding up
/// or adaptive re-spacing; clamped survivors keep equal weight. The result is
/// sorted ascending, so a first-frame window has the zero shift first and a
/// last-frame window has it last.
pub fn plan_auto_correct_temporal(
    frame: crate::EffectFrameContext,
    time: TimelineTime,
    temporal_smoothing_seconds: f32,
) -> Result<AutoCorrectTemporalPlan, AutoCorrectTemporalPlanError> {
    if !temporal_smoothing_seconds.is_finite()
        || !(AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING..=AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING)
            .contains(&temporal_smoothing_seconds)
    {
        return Err(AutoCorrectTemporalPlanError::SmoothingOutOfRange);
    }
    let range = frame.available_range();
    if !range.contains(time)? {
        return Err(AutoCorrectTemporalPlanError::TimeOutOfRange);
    }
    let fps = frame.frame_rate();
    let local = time.checked_sub(range.start)?;
    let now = local.to_frame_position(fps, FrameRounding::Floor)?.frame;
    let last = range
        .duration
        .to_frame_position(fps, FrameRounding::Ceil)?
        .frame
        .checked_sub(1)
        .ok_or(TimelineTimeError::Overflow)?;
    if now < 0 || now > last {
        return Err(AutoCorrectTemporalPlanError::TimeOutOfRange);
    }
    // Exact microseconds from the authored f32, then an exact rational frame
    // span. The floor is intentional: the realized span never exceeds W.
    let width_us =
        TimelineTime::from_f64_quantized(f64::from(temporal_smoothing_seconds), 1_000_000)?;
    let total = width_us.to_frame_position(fps, FrameRounding::Floor)?.frame;
    let radius = if temporal_smoothing_seconds == 0.0 {
        0
    } else {
        (total / 2).max(1)
    };
    let offsets: &[i64] = if radius == 0 {
        &[0]
    } else {
        &[-radius, -1, 0, 1, radius]
    };
    let period = Rational::new(fps.den, fps.num);
    let mut shifts = Vec::with_capacity(AUTO_CORRECT_TEMPORAL_MAX_SAMPLES);
    for offset in offsets {
        let target = now.checked_add(*offset).ok_or(TimelineTimeError::Overflow)?.clamp(0, last);
        let sample_time = if target == now {
            // I7: the frame containing t contributes at t, not its grid tick.
            time
        } else {
            let tick = TimelineTime::from_frame_position(FramePosition::new(target, period))?;
            range.start.checked_add(tick)?
        };
        shifts.push(sample_time.checked_sub(time)?);
    }
    shifts.sort();
    shifts.dedup();
    if shifts.is_empty() || shifts.len() > AUTO_CORRECT_TEMPORAL_MAX_SAMPLES {
        return Err(AutoCorrectTemporalPlanError::InvalidPlan(
            "resolved window must contain between one and five distinct samples",
        ));
    }
    let mut slots = [TimelineTime::ZERO; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
    slots[..shifts.len()].copy_from_slice(&shifts);
    AutoCorrectTemporalPlan::new(slots, shifts.len() as u8)
}

/// Whether one authored property is currently animation-driven.
pub(crate) fn parameter_is_animated(
    effect: &crate::EffectNode,
    parameter_id: &mondrian_core::ParameterId,
) -> bool {
    effect.properties.iter().any(|(_, property)| {
        property.descriptor.parameter_id() == parameter_id
            && property.is_enabled()
            && property.is_animated()
    })
}

/// Read the authored static float for an unanimated property.
///
/// `None` means either the property is animated (the caller uses the separate
/// animation flag) or its authored value is not a float. A non-float static
/// control is treated as temporal-capable so the builder can reject it.
fn static_float_control(
    effect: &crate::EffectNode,
    parameter_id: &mondrian_core::ParameterId,
    fallback: f32,
) -> Option<f32> {
    if parameter_is_animated(effect, parameter_id) {
        return None;
    }
    match effect.evaluate_parameter(parameter_id, TimelineTime::ZERO) {
        None => Some(fallback),
        Some(PropertyValue::Float(value)) => Some(value),
        Some(_) => None,
    }
}

/// Shared temporal-capability predicate for the builder and the per-instance
/// contract specialisation.
///
/// A statically 100% blend is the universal identity: it declares no temporal
/// capability and emits no node. Every other instance is temporal-capable when
/// temporal smoothing is animated, or when its static smoothing value is
/// nonzero/out-of-domain/non-finite. Invalid or unreadable static values count
/// as capable so preparation keeps a finite-or-unbounded envelope and the
/// builder remains the fail-closed authority. A non-temporary instance keeps
/// the current-frame contract.
pub(crate) fn is_temporal_capable(
    smoothing_animated: bool,
    smoothing_static: Option<f32>,
    blend_animated: bool,
    blend_static: Option<f32>,
) -> bool {
    let blend_is_immutable_identity =
        !blend_animated && blend_static == Some(AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL);
    if blend_is_immutable_identity {
        return false;
    }
    smoothing_animated
        || smoothing_static.is_none_or(|smoothing| {
            !smoothing.is_finite()
                || !(AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING..=AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING)
                    .contains(&smoothing)
                || smoothing > 0.0
        })
}

/// Declared primary temporal input extent for one authored Auto Correct.
///
/// A temporal-capable instance (animated smoothing or nonzero static smoothing,
/// except a statically 100% blend) declares the conservative symmetric
/// `±available_range.duration` envelope. The op's own requirement stays tight
/// to the resolved shifts; the wider per-instance contract only keeps nested
/// temporal sampling within a finite closed window. Without a frame grid the
/// floor is `UNBOUNDED`, and the builder fails closed for temporal smoothing.
pub(crate) fn author_time_extent(
    effect: &crate::EffectNode,
    frame_context: Option<crate::EffectFrameContext>,
) -> crate::EffectTemporalInputExtent {
    use crate::EffectTemporalInputExtent;

    let id = |key: &str| {
        crate::EffectType::AutoCorrect
            .parameter_id(key)
            .expect("builtin Auto Correct parameter")
    };
    let smoothing_id = id("temporal_smoothing");
    let blend_id = id("blend_with_original");
    let smoothing_animated = parameter_is_animated(effect, &smoothing_id);
    let blend_animated = parameter_is_animated(effect, &blend_id);
    let smoothing_static = static_float_control(
        effect,
        &smoothing_id,
        AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING,
    );
    let blend_static =
        static_float_control(effect, &blend_id, AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL);
    if !is_temporal_capable(
        smoothing_animated,
        smoothing_static,
        blend_animated,
        blend_static,
    ) {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let Some(frame) = frame_context else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let span = crate::EffectTemporalSpan::Finite(frame.available_range().duration);
    EffectTemporalInputExtent { past: span, future: span }
}

fn validate_field(
    value: f32,
    field: &'static str,
    min: f32,
    max: f32,
) -> Result<f32, AutoCorrectError> {
    if !value.is_finite() {
        return Err(AutoCorrectError::NonFinite(field));
    }
    if !(min..=max).contains(&value) {
        return Err(AutoCorrectError::OutOfRange(field));
    }
    // Keep negative zero from producing a different content signature than the
    // exact zero endpoint.
    Ok(if value == 0.0 { 0.0 } else { value })
}

/// A pixel contributes to the global statistics iff its straight alpha is
/// finite and positive and its three colour samples are all finite.
fn is_eligible(pixel: &[f32; 4]) -> bool {
    pixel[3].is_finite()
        && pixel[3] > 0.0
        && pixel[0].is_finite()
        && pixel[1].is_finite()
        && pixel[2].is_finite()
}

/// The authored 8-bit level `round(clamp(value, 0, 1) * 255)`.
fn quantize(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Smallest occupied bin for a zero black trim, otherwise the smallest bin
/// whose cumulative count reaches the requested percentage of eligible pixels.
pub(crate) fn lower_trim_bin(histogram: &[u64; 256], count: u64, trim_black: f32) -> u8 {
    if trim_black == 0.0 {
        return histogram.iter().position(|sample_count| *sample_count > 0).unwrap_or(0) as u8;
    }
    let target = f64::from(trim_black) / 100.0 * count as f64;
    let mut cumulative = 0_u64;
    let mut selected = 255_usize;
    for (bin, sample_count) in histogram.iter().enumerate() {
        cumulative += *sample_count;
        if cumulative as f64 >= target {
            selected = bin;
            break;
        }
    }
    selected as u8
}

/// Largest occupied bin for a zero white trim, otherwise the largest bin whose
/// descending tail first reaches the requested percentage of eligible pixels.
pub(crate) fn upper_trim_bin(histogram: &[u64; 256], count: u64, trim_white: f32) -> u8 {
    if trim_white == 0.0 {
        return histogram.iter().rposition(|sample_count| *sample_count > 0).unwrap_or(255) as u8;
    }
    let target = f64::from(trim_white) / 100.0 * count as f64;
    let mut tail = 0_u64;
    let mut selected = 0_usize;
    for (bin, sample_count) in histogram.iter().enumerate().rev() {
        tail += *sample_count;
        if tail as f64 >= target {
            selected = bin;
            break;
        }
    }
    selected as u8
}

/// Base levels stretch for one continuous Float32 sample, before neutralization.
fn base_curve_value(value: f32, lower: f32, upper: f32) -> f32 {
    let clamped = value.clamp(0.0, 1.0);
    if upper > lower {
        ((clamped - lower) / (upper - lower)).clamp(0.0, 1.0)
    } else {
        clamped
    }
}

/// Base levels stretch evaluated at a quantized bin centre for statistics.
fn base_curve_stat(histogram_bin: usize, lower: f32, upper: f32) -> f64 {
    let value = histogram_bin as f64 / 255.0;
    if upper > lower {
        let lower = f64::from(lower);
        let upper = f64::from(upper);
        ((value - lower) / (upper - lower)).clamp(0.0, 1.0)
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Stability clamp for the full-strength midtone gamma ratio.
fn clamp_gamma_raw(raw_gamma: f64) -> f64 {
    raw_gamma.clamp(0.25, 4.0)
}

/// Computes the per-channel midtone gamma exponents. Returns all ones when the
/// neutral layer is disabled, has no midtone support, or anchors are equal.
fn midtone_gammas(
    histograms: &[[u64; 256]; 3],
    lower: [f32; 3],
    upper: [f32; 3],
    strength: f32,
) -> [f64; 3] {
    let mut log_anchors = [0.0_f64; 3];
    let mut supported = true;
    for channel in 0..3 {
        let histogram = &histograms[channel];
        let mut weight_total = 0.0_f64;
        let mut weighted_log = 0.0_f64;
        for (bin, sample_count) in histogram.iter().enumerate() {
            if *sample_count == 0 {
                continue;
            }
            let t = base_curve_stat(bin, lower[channel], upper[channel]);
            let weight = 4.0 * t * (1.0 - t);
            if weight > 0.0 {
                let count = *sample_count as f64;
                weight_total += count * weight;
                weighted_log += count * weight * t.ln();
            }
        }
        if weight_total > 0.0 && weighted_log.is_finite() {
            let anchor = weighted_log / weight_total;
            if anchor.is_finite() {
                log_anchors[channel] = anchor;
                continue;
            }
        }
        supported = false;
        break;
    }
    if !supported {
        return [1.0; 3];
    }
    // Equal anchors are exactly neutral; bypass the power without relying on
    // floating-point division to rediscover that equality.
    if log_anchors[0] == log_anchors[1] && log_anchors[1] == log_anchors[2] {
        return [1.0; 3];
    }
    let mean_log = (log_anchors[0] + log_anchors[1] + log_anchors[2]) / 3.0;
    let strength = f64::from(strength);
    let mut gammas = [1.0_f64; 3];
    for channel in 0..3 {
        let raw_gamma = mean_log / log_anchors[channel];
        let clamped = clamp_gamma_raw(raw_gamma);
        gammas[channel] = 1.0 + strength * (clamped - 1.0);
    }
    gammas
}

/// Builds the 257-knot piecewise-linear transfer `t -> t^gamma`.
fn build_gamma_curve(gamma: f64) -> [f32; 257] {
    let mut curve = [0.0_f32; 257];
    for (index, knot) in curve.iter_mut().enumerate().skip(1).take(255) {
        *knot = ((index as f64) / 256.0).powf(gamma) as f32;
    }
    curve[256] = 1.0;
    curve
}

fn evaluate_gamma_curve(curve: &[f32; 257], t: f32) -> f32 {
    let scaled = t * 256.0;
    let index = (scaled.floor() as usize).min(255);
    let fraction = scaled - index as f32;
    curve[index] + (curve[index + 1] - curve[index]) * fraction
}

struct ChannelTone {
    lower: f32,
    upper: f32,
    gamma_curve: Option<[f32; 257]>,
}

fn build_tones(
    histograms: &[[u64; 256]; 3],
    count: u64,
    grade: &AutoCorrectGrade,
) -> [ChannelTone; 3] {
    let mut lower = [0.0_f32; 3];
    let mut upper = [1.0_f32; 3];
    for channel in 0..3 {
        let lower_bin = lower_trim_bin(&histograms[channel], count, grade.trim_black());
        let upper_bin = upper_trim_bin(&histograms[channel], count, grade.trim_white());
        lower[channel] = lower_bin as f32 / 255.0;
        upper[channel] = upper_bin as f32 / 255.0;
    }
    let gammas = if grade.neutral_midtones() > 0.0 {
        midtone_gammas(histograms, lower, upper, grade.neutral_midtones())
    } else {
        [1.0; 3]
    };
    [0, 1, 2].map(|channel| ChannelTone {
        lower: lower[channel],
        upper: upper[channel],
        gamma_curve: if gammas[channel] == 1.0 {
            None
        } else {
            Some(build_gamma_curve(gammas[channel]))
        },
    })
}

/// Error from the cancellable Auto Correct adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum AutoCorrectControlledError<E> {
    /// Domain or execution admission failed before any pixel was changed.
    AutoCorrect(AutoCorrectError),
    /// The caller's cancellation checkpoint failed.
    Checkpoint(E),
}

/// Applies Auto Correct to a complete frame, yielding to `checkpoint` between chunks.
///
/// The caller must pass the complete raster: both histograms and mapping are global.
/// On error the working raster may be partially mutated; callers must not publish it.
pub(crate) fn apply_auto_correct_f32_controlled<E>(
    extent: crate::EffectFrameExtent,
    pixels: &mut [[f32; 4]],
    grade: &AutoCorrectGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, AutoCorrectControlledError<E>> {
    grade.execution_admission().map_err(AutoCorrectControlledError::AutoCorrect)?;
    if (extent.width() as usize).checked_mul(extent.height() as usize) != Some(pixels.len()) {
        return Err(AutoCorrectControlledError::AutoCorrect(
            AutoCorrectError::InvalidRaster,
        ));
    }
    if grade.is_identity() {
        return Ok(false);
    }

    let histogram =
        scan_eligible(pixels, checkpoint).map_err(AutoCorrectControlledError::Checkpoint)?;
    let gain = if let Some(profile) = grade.metering.filter(|_| histogram.eligible != 0) {
        use crate::face_detection::{detect_controlled, FacePlan, InferenceError};
        let plan = FacePlan::new(profile, extent);
        let regions =
            detect_controlled(&plan, pixels, checkpoint).map_err(|error| match error {
                InferenceError::InvalidRaster => {
                    AutoCorrectControlledError::AutoCorrect(AutoCorrectError::InvalidRaster)
                }
                InferenceError::Interrupted(e) => AutoCorrectControlledError::Checkpoint(e),
            })?;
        face_gain(
            pixels,
            extent.width() as usize,
            regions,
            profile.space().luminance_coefficients(),
        )
    } else {
        1.
    };
    map_histogram(
        pixels,
        &histogram.rgb,
        histogram.eligible,
        grade,
        gain,
        checkpoint,
    )
    .map_err(AutoCorrectControlledError::Checkpoint)
}

// Each pixel contributes at most once per channel, so every counter is
// bounded by the length of this slice. Only pooling across frames needs
// checked addition.
fn scan_eligible<E>(
    pixels: &[[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<FrameHistogram, E> {
    let mut histograms = [[0_u64; 256]; 3];
    let mut eligible_count = 0_u64;
    for chunk in pixels.chunks(CHECKPOINT_STRIDE) {
        checkpoint()?;
        for pixel in chunk {
            if !is_eligible(pixel) {
                continue;
            }
            eligible_count += 1;
            for channel in 0..3 {
                histograms[channel][quantize(pixel[channel]) as usize] += 1;
            }
        }
    }
    Ok(FrameHistogram { rgb: histograms, eligible: eligible_count })
}

// Equal-area central samples give each detection the same voting power
// regardless of its size. Meter before the stretch, in scene-linear light.
// At most 512 votes of 12 bits keep the reduction exact on both backends.
fn face_gain(
    pixels: &[[f32; 4]],
    width: usize,
    regions: crate::face_detection::FaceRegions,
    luma: [f32; 3],
) -> f32 {
    let mut votes = 0u32;
    let mut total = 0u32;
    for [left, top, right, bottom] in regions {
        if left >= right || top >= bottom {
            continue;
        }
        let sample = |a: u32, b: u32, i: usize| a as usize + ((9 + 2 * i) * (b - a) as usize) / 32;
        for y in 0..8 {
            let row = sample(top, bottom, y) * width;
            for x in 0..8 {
                let pixel = &pixels[row + sample(left, right, x)];
                if !is_eligible(pixel) {
                    continue;
                }
                let value = pixel[0] * luma[0] + pixel[1] * luma[1] + pixel[2] * luma[2];
                total += (value.clamp(0., 1.) * 4095. + 0.5) as u32;
                votes += 1;
            }
        }
    }
    if votes == 0 {
        1.
    } else {
        (0.30 * 4095. * votes as f32 / total.max(1) as f32).clamp(2. / 3., 1.5)
    }
}

fn map_histogram<E>(
    pixels: &mut [[f32; 4]],
    histograms: &[[u64; 256]; 3],
    count: u64,
    grade: &AutoCorrectGrade,
    gain: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if count == 0 {
        return Ok(false);
    }
    let tones = build_tones(histograms, count, grade);
    let blend = grade.blend_with_original() / 100.0;
    let mut changed = false;
    for chunk in pixels.chunks_mut(CHECKPOINT_STRIDE) {
        checkpoint()?;
        for pixel in chunk {
            if !is_eligible(pixel) {
                continue;
            }
            let original = [pixel[0], pixel[1], pixel[2]];
            let mut corrected = [0.0_f32; 3];
            for channel in 0..3 {
                let tone = &tones[channel];
                let t = base_curve_value(original[channel], tone.lower, tone.upper);
                let y = match &tone.gamma_curve {
                    Some(curve) => evaluate_gamma_curve(curve, t),
                    None => t,
                };
                corrected[channel] = y;
            }
            // Scale all channels together and pin the peak at one. Bypass
            // entirely on a miss to preserve ordinary levels bit for bit.
            if gain != 1. {
                let peak = corrected[0].max(corrected[1]).max(corrected[2]);
                let scale = gain / (1. + peak * (gain - 1.));
                corrected = corrected.map(|v| v * scale);
            }
            for channel in 0..3 {
                let y = corrected[channel];
                let z = if blend == 0.0 {
                    y
                } else if blend == 1.0 {
                    original[channel]
                } else {
                    let inverse = 1.0 - blend;
                    inverse * y + blend * original[channel]
                };
                corrected[channel] = z;
            }
            for channel in 0..3 {
                changed |= corrected[channel].to_bits() != original[channel].to_bits();
                pixel[channel] = corrected[channel];
            }
        }
    }
    Ok(changed)
}

/// Applies a grade to the complete raster, with no cancellation point.
///
/// Returns the typed admission error before touching any pixel when unsupported
/// temporal or scene state is present. Otherwise the returned flag is true iff
/// at least one output RGB bit changed.
pub fn auto_correct_frame_f32(
    extent: crate::EffectFrameExtent,
    pixels: &mut [[f32; 4]],
    grade: &AutoCorrectGrade,
) -> Result<bool, AutoCorrectError> {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    match apply_auto_correct_f32_controlled(extent, pixels, grade, &mut checkpoint) {
        Ok(changed) => Ok(changed),
        Err(AutoCorrectControlledError::AutoCorrect(error)) => Err(error),
        Err(AutoCorrectControlledError::Checkpoint(never)) => match never {},
    }
}

/// Per-frame integer RGB histogram and eligible-pixel count for temporal Auto Correct.
///
/// Each eligible pixel votes once in every channel histogram. Both the counts
/// and the eligible count are exact integers so contributing frames can be
/// pooled without floating-point renormalisation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameHistogram {
    pub(crate) rgb: [[u64; 256]; 3],
    pub(crate) eligible: u64,
}

impl Default for FrameHistogram {
    fn default() -> Self {
        Self { rgb: [[0; 256]; 3], eligible: 0 }
    }
}

/// Cancellable temporal Auto Correct failure, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum AutoCorrectTemporalControlledError<E> {
    /// The caller's cancellation checkpoint failed.
    Checkpoint(E),
    /// One supplied raster does not have the same pixel count as the current frame.
    ExtentMismatch { expected: usize, actual: usize },
    /// The caller supplied a malformed chronological window description.
    InvalidWindow(&'static str),
    /// An integer histogram count overflowed `u64`.
    CountOverflow,
}

impl<E: std::fmt::Display> std::fmt::Display for AutoCorrectTemporalControlledError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "auto correct temporal checkpoint failed: {error}")
            }
            Self::ExtentMismatch { expected, actual } => write!(
                formatter,
                "auto correct temporal raster extent mismatch: expected {expected} pixels, got {actual}"
            ),
            Self::InvalidWindow(reason) => {
                write!(formatter, "auto correct temporal window is invalid: {reason}")
            }
            Self::CountOverflow => {
                write!(formatter, "auto correct temporal histogram count overflowed")
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for AutoCorrectTemporalControlledError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentMismatch { .. } | Self::InvalidWindow(_) | Self::CountOverflow => None,
        }
    }
}

/// Scan one complete frame into its quantized integer histograms.
///
/// Cancellation is checked before the scan and before every
/// [`CHECKPOINT_STRIDE`] chunk; the histogram is a local value and is never
/// published on failure.
pub(crate) fn scan_frame_histogram<E>(
    pixels: &[[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<FrameHistogram, AutoCorrectTemporalControlledError<E>> {
    checkpoint().map_err(AutoCorrectTemporalControlledError::Checkpoint)?;
    scan_eligible(pixels, checkpoint).map_err(AutoCorrectTemporalControlledError::Checkpoint)
}

/// Average per-channel 1-Wasserstein / CDF-L1 distance between two frame histograms.
///
/// With `F_c(b) = (sum_{k=0..=b} h[c][k]) / n` for channel `c` and eligible count
/// `n`, the score is
///
/// ```text
/// S = (1 / (3 * 255)) * sum_{c=0..2} sum_{b=0..254} |F_first[c](b) - F_second[c](b)|
/// ```
///
/// This is the average level-unit Wasserstein distance of the three marginal
/// RGB distributions: identical histograms score `0`, a pure `0 -> 1` (`0 -> 255`)
/// level shift scores `1`, and only marginal channel distributions are compared
/// (no spatial, joint-RGB or perceptual model). The result is clamped to
/// `[0, 1]` to absorb floating-point summation noise at the mathematical
/// boundary. `None` means the score is undefined because either frame has no
/// eligible pixel; the caller treats that as a scene barrier.
pub(crate) fn scene_change_score(first: &FrameHistogram, second: &FrameHistogram) -> Option<f64> {
    if first.eligible == 0 || second.eligible == 0 {
        return None;
    }
    let mut total = 0.0_f64;
    for channel in 0..3 {
        let mut first_cumulative = 0_u64;
        let mut second_cumulative = 0_u64;
        for bin in 0..255 {
            first_cumulative += first.rgb[channel][bin];
            second_cumulative += second.rgb[channel][bin];
            let first_fraction = first_cumulative as f64 / first.eligible as f64;
            let second_fraction = second_cumulative as f64 / second.eligible as f64;
            total += (first_fraction - second_fraction).abs();
        }
    }
    Some((total / (3.0 * 255.0)).clamp(0.0, 1.0))
}

/// Whether the adjacent selected frames form a scene-cut boundary.
///
/// `scene_detection == 0` never cuts. A nonzero authored threshold cuts when
/// either frame has no eligible pixel, or when the score is greater than or
/// equal to the threshold promoted to `f64`. A higher authored threshold is
/// therefore stricter.
pub(crate) fn is_scene_cut(
    first: &FrameHistogram,
    second: &FrameHistogram,
    threshold: f32,
) -> bool {
    match scene_change_score(first, second) {
        None => true,
        Some(score) => score >= f64::from(threshold),
    }
}

/// Maximal contiguous contributing run containing `current_index`.
pub(crate) fn contributing_run(
    histograms: &[FrameHistogram; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    len: usize,
    current_index: usize,
    scene_detection: f32,
) -> (usize, usize) {
    if scene_detection == 0.0 {
        return (0, len - 1);
    }
    let mut start = current_index;
    while start > 0 && !is_scene_cut(&histograms[start - 1], &histograms[start], scene_detection) {
        start -= 1;
    }
    let mut end = current_index;
    while end + 1 < len && !is_scene_cut(&histograms[end], &histograms[end + 1], scene_detection) {
        end += 1;
    }
    (start, end)
}

/// Sum the contributing run's integer histograms and eligible counts exactly.
fn pool_frame_histograms<E>(
    histograms: &[FrameHistogram; AUTO_CORRECT_TEMPORAL_MAX_SAMPLES],
    start: usize,
    end: usize,
) -> Result<([[u64; 256]; 3], u64), AutoCorrectTemporalControlledError<E>> {
    let mut pooled = [[0_u64; 256]; 3];
    let mut eligible = 0_u64;
    for histogram in &histograms[start..=end] {
        eligible = eligible
            .checked_add(histogram.eligible)
            .ok_or(AutoCorrectTemporalControlledError::CountOverflow)?;
        for (pooled_channel, histogram_channel) in pooled.iter_mut().zip(&histogram.rgb) {
            for (sum, count) in pooled_channel.iter_mut().zip(histogram_channel) {
                *sum = sum
                    .checked_add(*count)
                    .ok_or(AutoCorrectTemporalControlledError::CountOverflow)?;
            }
        }
    }
    Ok((pooled, eligible))
}

/// Apply bounded temporal Auto Correct to the current frame in place.
///
/// `window` is chronological and aligned with the resolved plan: its length is
/// the sample count (`1..=5`), `window[current_index]` is `None` for the
/// caller-owned current raster, and every other slot is `Some(neighbour)` with
/// the same pixel count as `current`. Slots beyond the window length are not
/// read (the executor passes `&window[..len]`).
///
/// The kernel scans current and every neighbour with the unchanged static
/// eligibility/quantization rule, applies the scene-reset run rule, pools the
/// contributing integer histograms, derives tones with the unchanged
/// [`build_tones`] and maps only the current frame. `current` may be partially
/// mutated when a checkpoint fails mid-map; callers must never publish it on
/// error. The function returns `Ok(false)` when the grade is a static identity,
/// when the current frame has no eligible pixel, or when no current output RGB
/// bit changes. Neighbour rasters are only read, never modified.
pub(crate) fn apply_auto_correct_temporal_f32_controlled<E>(
    current: &mut [[f32; 4]],
    window: &[Option<&[[f32; 4]]>],
    current_index: usize,
    grade: &AutoCorrectGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, AutoCorrectTemporalControlledError<E>> {
    if window.is_empty() || window.len() > AUTO_CORRECT_TEMPORAL_MAX_SAMPLES {
        return Err(AutoCorrectTemporalControlledError::InvalidWindow(
            "temporal window must contain between one and five samples",
        ));
    }
    if current_index >= window.len() {
        return Err(AutoCorrectTemporalControlledError::InvalidWindow(
            "current sample index is outside the temporal window",
        ));
    }
    for (index, slot) in window.iter().enumerate() {
        if index == current_index {
            if slot.is_some() {
                return Err(AutoCorrectTemporalControlledError::InvalidWindow(
                    "current temporal slot must be the caller-owned current raster",
                ));
            }
            continue;
        }
        let Some(sample) = slot else {
            return Err(AutoCorrectTemporalControlledError::InvalidWindow(
                "every non-current temporal slot must name a neighbour raster",
            ));
        };
        if sample.len() != current.len() {
            return Err(AutoCorrectTemporalControlledError::ExtentMismatch {
                expected: current.len(),
                actual: sample.len(),
            });
        }
    }
    if grade.is_identity() {
        return Ok(false);
    }

    let len = window.len();
    let mut histograms = [FrameHistogram::default(); AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
    for (index, slot) in window.iter().enumerate() {
        let pixels: &[[f32; 4]] = match slot {
            None => &current[..],
            Some(pixels) => pixels,
        };
        histograms[index] = scan_frame_histogram(pixels, checkpoint)?;
    }
    // The current frame always contributes to its own run; an empty current
    // frame is returned bit-unchanged, exactly like the static kernel.
    if histograms[current_index].eligible == 0 {
        return Ok(false);
    }
    let (start, end) = contributing_run(&histograms, len, current_index, grade.scene_detection());
    let (pooled, count) = pool_frame_histograms(&histograms, start, end)?;
    map_histogram(current, &pooled, count, grade, 1., checkpoint)
        .map_err(AutoCorrectTemporalControlledError::Checkpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    #[test]
    fn face_metering_never_publishes_on_interruption_or_invalid_grid() {
        use crate::face_detection::{FaceModel, FaceProfile};
        let grade = AutoCorrectGrade::default().with_face_metering(FaceProfile::new(
            FaceModel::YuNet2023,
            mondrian_core::WorkingColorSpace::LinearRec709,
        ));
        let original = vec![[0.25, 0.19, 0.17, 0.5]; 64 * 64];
        let mut pixels = original.clone();
        assert_eq!(
            auto_correct_frame_f32(crate::EffectFrameExtent::new(63, 64), &mut pixels, &grade),
            Err(AutoCorrectError::InvalidRaster)
        );
        let mut polls = 0;
        let result = apply_auto_correct_f32_controlled(
            crate::EffectFrameExtent::new(64, 64),
            &mut pixels,
            &grade,
            &mut || {
                polls += 1;
                if polls == 12 {
                    Err(())
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(
            result,
            Err(AutoCorrectControlledError::Checkpoint(()))
        ));
        assert_eq!(pixels, original);
    }

    #[test]
    fn face_exposure_is_bounded_and_balances_detections_independent_of_size() {
        let mut regions = [[0; 4]; crate::face_detection::MAX_FACES];
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.]; 1024];
        let meter = |p: &[[f32; 4]], r| face_gain(p, 32, r, [1., 0., 0.]);
        assert_eq!(meter(&pixels, regions), 1.);
        regions[0] = [0, 0, 16, 16];
        assert_eq!(meter(&pixels, regions), 1.5);
        for row in pixels.chunks_exact_mut(32) {
            row[16..].fill([0.6, 0., 0., 1.]);
        }
        regions[1] = [16, 0, 24, 8];
        assert!((meter(&pixels, regions) - 1.).abs() < 1e-5);
        for row in pixels.chunks_exact_mut(32) {
            row[..16].fill([0., 0., 0., 0.]);
        }
        assert_eq!(meter(&pixels, regions), 2. / 3.);
    }

    fn grade(values: [f32; 6]) -> AutoCorrectGrade {
        AutoCorrectGrade::new(
            values[0], values[1], values[2], values[3], values[4], values[5],
        )
        .expect("test grade must be valid")
    }

    fn with_field(index: usize, value: f32) -> Result<AutoCorrectGrade, AutoCorrectError> {
        let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 0.0];
        values[index] = value;
        AutoCorrectGrade::new(
            values[0], values[1], values[2], values[3], values[4], values[5],
        )
    }

    fn hash_of(grade: AutoCorrectGrade) -> u64 {
        let mut hasher = DefaultHasher::new();
        grade.hash(&mut hasher);
        hasher.finish()
    }

    fn bits(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }

    fn apply(pixels: &[[f32; 4]], grade: &AutoCorrectGrade) -> (Vec<[f32; 4]>, bool) {
        let mut out = pixels.to_vec();
        let changed = auto_correct_frame_f32(
            crate::EffectFrameExtent::new(out.len() as u32, 1),
            &mut out,
            grade,
        )
        .expect("supported grade");
        (out, changed)
    }

    fn bin_center(bin: usize) -> f32 {
        bin as f32 / 255.0
    }

    fn level(value: f32) -> f32 {
        quantize(value) as f32 / 255.0
    }

    fn pixels_with_counts(entries: &[(usize, usize)]) -> Vec<[f32; 4]> {
        let mut frame = Vec::new();
        for (bin, count) in entries {
            let value = bin_center(*bin);
            for _ in 0..*count {
                frame.push([value, value, value, 1.0]);
            }
        }
        frame
    }

    fn all_finite_in_unit_range(pixel: [f32; 4]) -> bool {
        pixel[..3]
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0 && *value <= 1.0)
    }

    #[test]
    fn k01_default_grade_has_exact_values_normalized_zeros_and_canonical_hash() {
        let default = AutoCorrectGrade::default();
        assert_eq!(
            default.temporal_smoothing_seconds().to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(default.scene_detection().to_bits(), 0.0_f32.to_bits());
        assert_eq!(default.trim_black(), 0.1);
        assert_eq!(default.trim_white(), 0.1);
        assert_eq!(default.neutral_midtones().to_bits(), 0.0_f32.to_bits());
        assert_eq!(default.blend_with_original().to_bits(), 0.0_f32.to_bits());
        assert!(!default.is_identity());
        assert_eq!(default, grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]));

        let negative_zeros = AutoCorrectGrade::new(-0.0, -0.0, 0.0, 0.0, -0.0, -0.0)
            .expect("signed zeros are in-domain");
        assert_eq!(negative_zeros.temporal_smoothing_seconds().to_bits(), 0);
        assert_eq!(negative_zeros.scene_detection().to_bits(), 0);
        assert_eq!(negative_zeros.trim_black().to_bits(), 0);
        assert_eq!(negative_zeros.trim_white().to_bits(), 0);
        assert_eq!(negative_zeros.neutral_midtones().to_bits(), 0);
        assert_eq!(negative_zeros.blend_with_original().to_bits(), 0);
        assert_eq!(negative_zeros, grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));

        let mut expected = DefaultHasher::new();
        for field in [
            default.temporal_smoothing_seconds(),
            default.scene_detection(),
            default.trim_black(),
            default.trim_white(),
            default.neutral_midtones(),
            default.blend_with_original(),
        ] {
            field.to_bits().hash(&mut expected);
        }
        assert_eq!(hash_of(default), expected.finish());
        assert_eq!(
            hash_of(default),
            hash_of(grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]))
        );
    }

    #[test]
    fn k02_all_six_domain_endpoints_are_accepted_and_retained() {
        let endpoints = [
            (0, 0.0_f32, AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING),
            (1, 0.0_f32, AUTO_CORRECT_MAX_SCENE_DETECTION),
            (2, 0.0_f32, AUTO_CORRECT_MAX_TRIM_BLACK),
            (3, 0.0_f32, AUTO_CORRECT_MAX_TRIM_WHITE),
            (4, 0.0_f32, AUTO_CORRECT_MAX_NEUTRAL_MIDTONES),
            (5, 0.0_f32, AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL),
        ];
        for (index, low, high) in endpoints {
            let low_grade = with_field(index, low).expect("lower endpoint");
            let high_grade = with_field(index, high).expect("upper endpoint");
            let low_fields = [
                low_grade.temporal_smoothing_seconds(),
                low_grade.scene_detection(),
                low_grade.trim_black(),
                low_grade.trim_white(),
                low_grade.neutral_midtones(),
                low_grade.blend_with_original(),
            ];
            let high_fields = [
                high_grade.temporal_smoothing_seconds(),
                high_grade.scene_detection(),
                high_grade.trim_black(),
                high_grade.trim_white(),
                high_grade.neutral_midtones(),
                high_grade.blend_with_original(),
            ];
            assert_eq!(low_fields[index], low);
            assert_eq!(high_fields[index], high);
            assert_eq!(low_fields[index].to_bits(), 0);
        }
        let identity = AutoCorrectGrade::new(0.0, 0.0, 0.0, 0.0, 0.0, 100.0)
            .expect("full original blend is valid");
        assert!(identity.is_identity());
    }

    #[test]
    fn k03_each_field_rejects_nonfinite_and_adjacent_out_of_range_values() {
        let names = [
            "temporal_smoothing",
            "scene_detection",
            "trim_black",
            "trim_white",
            "neutral_midtones",
            "blend_with_original",
        ];
        let bounds = [
            (0.0_f32, 10.0_f32),
            (0.0, 1.0),
            (0.0, 10.0),
            (0.0, 10.0),
            (0.0, 1.0),
            (0.0, 100.0),
        ];
        for (index, name) in names.iter().enumerate() {
            for nonfinite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let error = with_field(index, nonfinite).expect_err("nonfinite must fail");
                assert_eq!(error, AutoCorrectError::NonFinite(name));
                assert!(error.to_string().contains(name));
            }
            let (minimum, maximum) = bounds[index];
            let below = if minimum == 0.0 {
                -f32::MIN_POSITIVE
            } else {
                minimum - 0.01
            };
            let above = maximum + maximum.max(1.0) * 0.01;
            assert_eq!(
                with_field(index, below).expect_err("below minimum"),
                AutoCorrectError::OutOfRange(name)
            );
            assert_eq!(
                with_field(index, above).expect_err("above maximum"),
                AutoCorrectError::OutOfRange(name)
            );
            let error = with_field(index, above).expect_err("above maximum");
            assert!(error.to_string().contains(name));
        }
    }

    #[test]
    fn k04_hash_tracks_every_field_and_equates_equal_or_negative_zero_grades() {
        let base = AutoCorrectGrade::default();
        let variants = [
            grade([1.0, 0.0, 0.1, 0.1, 0.0, 0.0]),
            grade([0.0, 0.5, 0.1, 0.1, 0.0, 0.0]),
            grade([0.0, 0.0, 0.2, 0.1, 0.0, 0.0]),
            grade([0.0, 0.0, 0.1, 0.2, 0.0, 0.0]),
            grade([0.0, 0.0, 0.1, 0.1, 0.5, 0.0]),
            grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]),
        ];
        let mut hashes = std::collections::HashSet::new();
        assert!(hashes.insert(hash_of(base)));
        for variant in variants {
            assert_ne!(hash_of(base), hash_of(variant));
            assert!(hashes.insert(hash_of(variant)));
        }
        assert_eq!(
            hash_of(base),
            hash_of(grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]))
        );
        assert_eq!(
            hash_of(AutoCorrectGrade::new(-0.0, -0.0, 0.0, 0.0, -0.0, -0.0).unwrap()),
            hash_of(grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
        );
        for index in 0..6 {
            let normalized = with_field(index, -0.0).expect("negative zero is valid");
            let fields = [
                normalized.temporal_smoothing_seconds(),
                normalized.scene_detection(),
                normalized.trim_black(),
                normalized.trim_white(),
                normalized.neutral_midtones(),
                normalized.blend_with_original(),
            ];
            assert_eq!(fields[index].to_bits(), 0);
        }
    }

    #[test]
    fn k05_no_eligible_pixels_leaves_every_bit_unchanged() {
        let frame = vec![
            [2.0, -3.0, 0.5, 0.0],
            [0.2, 0.4, 0.6, -1.0],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 1.0],
            [0.5, 0.5, f32::NEG_INFINITY, 1.0],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, f32::INFINITY],
        ];
        for blend in [0.0_f32, 50.0, 100.0] {
            let active = grade([0.0, 0.0, 10.0, 10.0, 1.0, blend]);
            let mut out = frame.clone();
            assert_eq!(
                auto_correct_frame_f32(
                    crate::EffectFrameExtent::new(out.len() as u32, 1),
                    &mut out,
                    &active
                ),
                Ok(false)
            );
            for (actual, expected) in out.iter().zip(&frame) {
                assert_eq!(bits(*actual), bits(*expected));
            }
        }
    }

    #[test]
    fn k06_zero_trims_stretch_observed_extrema_and_keep_float_detail() {
        let original = vec![
            [0.05, 0.05, 0.05, 1.0],
            [0.25, 0.25, 0.25, 1.0],
            [0.501, 0.501, 0.501, 0.5],
            [0.5014, 0.5014, 0.5014, 0.75],
            [0.877, 0.877, 0.877, 0.25],
            [0.95, 0.95, 0.95, 1.0],
        ];
        let (out, changed) = apply(&original, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[5][0].to_bits(), 1.0_f32.to_bits());
        assert_eq!(out[5][3].to_bits(), 1.0_f32.to_bits());
        assert_ne!(bits(out[2]), bits(original[2]));
        assert_ne!(bits(out[3]), bits(original[3]));
        assert!(out[2][0] < out[3][0]);
        assert_eq!(quantize(original[2][0]), quantize(original[3][0]));
        assert_eq!(out[2][3].to_bits(), 0.5_f32.to_bits());
        assert_eq!(out[3][3].to_bits(), 0.75_f32.to_bits());
        assert_ne!(out[2][0].to_bits(), level(0.501).to_bits());
        assert_ne!(
            out[2][0].to_bits(),
            bin_center(quantize(0.501) as usize).to_bits()
        );
    }

    #[test]
    fn k07_trim_black_uses_percent_of_eligible_pixels_not_a_level_unit() {
        let frame = pixels_with_counts(&[
            (13, 5),
            (38, 5),
            (64, 10),
            (89, 10),
            (115, 20),
            (140, 10),
            (166, 10),
            (191, 10),
            (217, 10),
            (242, 10),
        ]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 10.0, 0.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[5][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[9][0].to_bits(), 0.0_f32.to_bits());
        assert!(out[10][0] > 0.0 && out[10][0] < 1.0);
        assert!(out[80][0] > 0.0 && out[80][0] < 1.0);
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));

        let mut padded = frame.clone();
        padded.insert(0, [0.95, 0.05, 0.5, 0.0]);
        padded.push([0.0, 1.0, 0.0, -1.0]);
        let (padded_out, _) = apply(&padded, &active);
        for (original_index, padded_index) in (0..frame.len()).enumerate() {
            assert_eq!(
                bits(padded_out[padded_index + 1]),
                bits(out[original_index])
            );
        }
        assert_eq!(bits(padded_out[0]), bits([0.95, 0.05, 0.5, 0.0]));
        assert_eq!(
            bits(padded_out[padded.len() - 1]),
            bits([0.0, 1.0, 0.0, -1.0])
        );
    }

    #[test]
    fn k08_trim_white_uses_independent_descending_tail_rank() {
        let frame = pixels_with_counts(&[
            (13, 5),
            (38, 5),
            (64, 10),
            (89, 10),
            (115, 30),
            (140, 10),
            (166, 10),
            (191, 10),
            (217, 5),
            (242, 5),
        ]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 0.0, 10.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert!(out[70][0] > 0.0 && out[70][0] < 1.0);
        assert_eq!(bits(out[90]), bits([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));

        let reversed: Vec<[f32; 4]> = frame.iter().rev().copied().collect();
        let (reverse_out, _) = apply(&reversed, &active);
        for index in 0..frame.len() {
            assert_eq!(bits(reverse_out[index]), bits(out[frame.len() - 1 - index]));
        }
    }

    #[test]
    fn k09_dominant_bin_ties_are_indivisible_and_order_independent() {
        let mut frame = Vec::new();
        for _ in 0..6 {
            let value = bin_center(100);
            frame.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(150);
            frame.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(220);
            frame.push([value, value, value, 1.0]);
        }
        let active = grade([0.0, 0.0, 10.0, 0.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        for pixel in &out[..6] {
            assert_eq!(pixel[0].to_bits(), 0.0_f32.to_bits());
        }
        for pixel in &out[6..8] {
            assert!(pixel[0] > 0.0 && pixel[0] < 1.0);
        }
        for pixel in &out[8..10] {
            assert_eq!(pixel[0], 1.0);
        }
        let reversed: Vec<[f32; 4]> = frame.iter().rev().copied().collect();
        let (reverse_out, _) = apply(&reversed, &active);
        for (index, pixel) in out.iter().enumerate() {
            assert_eq!(bits(reverse_out[frame.len() - 1 - index]), bits(*pixel));
        }

        let mut white_tie = vec![[bin_center(200), bin_center(200), bin_center(200), 1.0]; 6];
        for _ in 0..2 {
            let value = bin_center(100);
            white_tie.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(10);
            white_tie.push([value, value, value, 1.0]);
        }
        let active_white = grade([0.0, 0.0, 0.0, 10.0, 0.0, 0.0]);
        let (white_out, _) = apply(&white_tie, &active_white);
        for pixel in &white_out[..6] {
            assert_eq!(bits(*pixel), bits([1.0, 1.0, 1.0, 1.0]));
        }
        for pixel in &white_out[6..8] {
            assert!(pixel[0] > 0.0 && pixel[0] < 1.0);
        }

        let mut protected = vec![[0.0, 0.0, 0.0, 1.0]; 6];
        for bin in [10, 100, 150, 240] {
            let value = bin_center(bin);
            protected.push([value, value, value, 1.0]);
        }
        let (protected_out, _) = apply(&protected, &active);
        for pixel in &protected_out[..6] {
            assert_eq!(bits(*pixel), bits([0.0, 0.0, 0.0, 1.0]));
        }
        assert!(protected_out[6][0] > 0.0 && protected_out[6][0] < 1.0);
        assert_eq!(protected_out[9][0], 1.0);
    }

    #[test]
    fn k10_per_channel_curve_is_monotone_clipped_and_retains_sub_bin_slope() {
        let frame = pixels_with_counts(&[(0, 5), (50, 5), (100, 80), (150, 5), (255, 5)]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(bits(out[0]), bits([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(bits(out[5]), bits([0.0, 0.0, 0.0, 1.0]));
        let lower = bin_center(50);
        let upper = bin_center(150);
        let expected = ((bin_center(100) - lower) / (upper - lower)).clamp(0.0, 1.0);
        assert_eq!(out[10][0].to_bits(), expected.to_bits());
        assert!(out[10][0] > 0.0 && out[10][0] < 1.0);
        assert_eq!(bits(out[90]), bits([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));
        for index in 1..frame.len() {
            assert!(out[index][0] >= out[index - 1][0]);
        }

        let near = (50.0_f32 + 0.1) / 255.0;
        let near_more = (50.0_f32 + 0.4) / 255.0;
        assert_eq!(quantize(near), 50);
        assert_eq!(quantize(near_more), 50);
        let sub_bin = vec![
            [near, near, near, 1.0],
            [near_more, near_more, near_more, 1.0],
            [bin_center(200), bin_center(200), bin_center(200), 1.0],
        ];
        let (sub_out, _) = apply(&sub_bin, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert_ne!(sub_out[0][0].to_bits(), sub_out[1][0].to_bits());
        assert!(sub_out[0][0] < sub_out[1][0]);
        assert!(sub_out[0][0] > 0.0);

        // Per-channel independence: a flat red channel must not disable the
        // stretch of green and blue.
        let coloured = vec![[0.4, 0.2, 0.1, 1.0], [0.4, 0.8, 0.9, 1.0]];
        let (coloured_out, _) = apply(&coloured, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert_eq!(coloured_out[0][0].to_bits(), coloured[0][0].to_bits());
        assert_eq!(coloured_out[1][0].to_bits(), coloured[1][0].to_bits());
        assert_eq!(coloured_out[0][1].to_bits(), 0.0_f32.to_bits());
        assert_eq!(coloured_out[0][2].to_bits(), 0.0_f32.to_bits());
        assert_eq!(coloured_out[1][1].to_bits(), 1.0_f32.to_bits());
        assert!(coloured_out[1][2] > 0.0 && coloured_out[1][2] < 1.0);
    }

    #[test]
    fn k11_flat_inputs_have_identity_stretch_without_nan_for_every_combination() {
        let gray = vec![[0.42, 0.42, 0.42, 0.25]; 4];
        let colored = vec![[0.42, 0.3, 0.8, 0.25]; 4];
        for (black, white) in [(0.0_f32, 0.0_f32), (0.1, 0.1), (10.0, 10.0)] {
            for strength in [0.0_f32, 0.5, 1.0] {
                for blend in [0.0_f32, 50.0, 100.0] {
                    let active = grade([0.0, 0.0, black, white, strength, blend]);
                    let (gray_out, _) = apply(&gray, &active);
                    let (colored_out, _) = apply(&colored, &active);
                    for (actual, expected) in gray_out.iter().zip(&gray) {
                        assert!(all_finite_in_unit_range(*actual));
                        assert_eq!(actual[3].to_bits(), expected[3].to_bits());
                        assert_eq!(bits(*actual), bits(*expected));
                    }
                    for (actual, expected) in colored_out.iter().zip(&colored) {
                        assert!(all_finite_in_unit_range(*actual));
                        assert_eq!(actual[3].to_bits(), expected[3].to_bits());
                        if strength == 0.0 || blend == 100.0 {
                            assert_eq!(bits(*actual), bits(*expected));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn k12_flat_colour_neutralizes_when_supported_and_extreme_bins_fall_back() {
        let flat_colour = vec![[bin_center(64), bin_center(115), bin_center(204), 0.5]; 8];
        let active = grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let (out, changed) = apply(&flat_colour, &active);
        assert!(changed);
        assert!(all_finite_in_unit_range(out[0]));
        let minimum = out[0][..3].iter().copied().fold(f32::INFINITY, f32::min);
        let maximum = out[0][..3].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(maximum - minimum <= 1.0e-4);
        assert!(minimum > 0.0 && maximum < 1.0);
        assert_ne!(bits(out[0]), bits(flat_colour[0]));
        assert_eq!(out[0][3].to_bits(), 0.5_f32.to_bits());

        let black_and_white = vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]];
        let (fallback, changed) = apply(&black_and_white, &active);
        assert!(!changed);
        for (actual, expected) in fallback.iter().zip(&black_and_white) {
            assert_eq!(bits(*actual), bits(*expected));
        }
    }

    #[test]
    fn k13_zero_neutral_strength_is_exactly_the_base_stretch() {
        let frame = vec![
            [level(0.2), level(0.2), level(0.2), 1.0],
            [bin_center(128), bin_center(128), bin_center(128), 0.5],
            [level(0.8), level(0.8), level(0.8), 0.25],
        ];
        let lower = level(0.2);
        let upper = level(0.8);
        let (zero_strength, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        for (pixel, original) in zero_strength.iter().zip(&frame) {
            let expected = ((original[0] - lower) / (upper - lower)).clamp(0.0, 1.0);
            assert_eq!(pixel[0], expected);
            let actual = bits(*pixel);
            assert_eq!(actual[0], expected.to_bits());
            assert_eq!(actual[1], expected.to_bits());
            assert_eq!(actual[2], expected.to_bits());
            assert_eq!(pixel[3].to_bits(), original[3].to_bits());
        }
        let (no_neutral, _) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.5, 0.0]));
        for (pixel, expected) in no_neutral.iter().zip(&zero_strength) {
            assert!(pixel[..3].iter().all(|value| value.is_finite()));
            assert_eq!(bits(*pixel), bits(*expected));
        }
    }

    #[test]
    fn k14_equal_channel_samples_keep_equal_outputs_after_neutralization() {
        let frame: Vec<[f32; 4]> = [13, 64, 128, 191, 242]
            .iter()
            .map(|bin| {
                let value = bin_center(*bin);
                [value, value, value, 0.5]
            })
            .collect();
        for strength in [0.25_f32, 0.5, 1.0] {
            let (out, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, strength, 0.0]));
            assert!(changed);
            for (pixel, original) in out.iter().zip(&frame) {
                assert_eq!(bits(*pixel)[0], bits(*pixel)[1]);
                assert_eq!(bits(*pixel)[1], bits(*pixel)[2]);
                assert_eq!(pixel[3].to_bits(), original[3].to_bits());
            }
        }
    }

    #[test]
    fn k15_unequal_anchors_move_toward_equality_and_gamma_ratio_is_clamped() {
        let flat_colour = vec![[bin_center(64), bin_center(115), bin_center(204), 1.0]; 8];
        let (base, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(!changed);
        for (pixel, original) in base.iter().zip(&flat_colour) {
            assert_eq!(bits(*pixel), bits(*original));
        }

        let (full, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        assert!(changed);
        let minimum = full[0][..3].iter().copied().fold(f32::INFINITY, f32::min);
        let maximum = full[0][..3].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(maximum - minimum <= 1.0e-4);
        assert!(minimum > 0.0 && maximum < 1.0);
        assert_eq!(full[0][3].to_bits(), 1.0_f32.to_bits());
        for pixel in &full[1..] {
            assert_eq!(bits(*pixel), bits(full[0]));
        }

        let (half, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 0.5, 0.0]));
        assert!(changed);
        for channel in 0..3 {
            let before = flat_colour[0][channel];
            let after = full[0][channel];
            let middle = half[0][channel];
            let low = before.min(after);
            let high = before.max(after);
            assert!(middle >= low - 1.0e-6 && middle <= high + 1.0e-6);
        }
        assert_ne!(bits(half[0]), bits(base[0]));
        assert_ne!(bits(half[0]), bits(full[0]));

        let extreme_flat = vec![[bin_center(1), bin_center(230), bin_center(230), 1.0]; 8];
        let (out, changed) = apply(&extreme_flat, &grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        assert!(changed);
        for pixel in &out {
            assert!(all_finite_in_unit_range(*pixel));
        }
        assert!(out[0][0] > extreme_flat[0][0]);
        assert!(out[0][1] < extreme_flat[0][1]);
        assert_eq!(out[0][1].to_bits(), out[0][2].to_bits());
        assert_eq!(out[0][3].to_bits(), 1.0_f32.to_bits());
        assert_eq!(clamp_gamma_raw(0.1), 0.25);
        assert_eq!(clamp_gamma_raw(10.0), 4.0);
        assert_eq!(clamp_gamma_raw(1.0), 1.0);
    }

    #[test]
    fn k16_rgb_transition_is_independent_of_alpha_and_alpha_is_preserved() {
        let frame = vec![
            [0.2, 0.4, 0.8, 1.0],
            [0.4, 0.2, 0.8, f32::MIN_POSITIVE],
            [0.8, 0.8, 0.2, 0.5],
        ];
        let active = grade([0.0, 0.0, 0.0, 0.0, 0.75, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        let mut alpha_group = frame.clone();
        for pixel in &mut alpha_group {
            pixel[3] = 1.0;
        }
        let (group_out, changed) = apply(&alpha_group, &active);
        assert!(changed);
        for index in 0..frame.len() {
            assert_eq!(bits(out[index])[..3], bits(group_out[index])[..3]);
            assert_eq!(out[index][3].to_bits(), frame[index][3].to_bits());
        }
    }

    #[test]
    fn k17_ineligible_pixels_never_affect_statistics_or_output() {
        let eligible = [
            [0.2, 0.3, 0.45, 1.0],
            [0.4, 0.5, 0.6, 0.8],
            [0.65, 0.7, 0.75, 0.5],
            [0.85, 0.9, 0.95, 0.25],
        ];
        let ineligible_one = [
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, -1.0],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 0.3],
            [0.5, 0.5, f32::NEG_INFINITY, 0.3],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, f32::INFINITY],
        ];
        let ineligible_two = [
            [0.9, 0.1, 0.3, 0.0],
            [0.2, 0.2, 0.2, -2.0],
            [f32::INFINITY, 0.9, 0.1, 1.0],
            [0.8, f32::NEG_INFINITY, 0.2, 0.3],
            [0.2, 0.9, f32::INFINITY, 0.3],
            [0.7, 0.2, 0.7, f32::NEG_INFINITY],
            [0.6, 0.3, 0.3, f32::NAN],
        ];
        let mut frame_one = eligible.to_vec();
        frame_one.extend_from_slice(&ineligible_one);
        let mut frame_two = eligible.to_vec();
        frame_two.extend_from_slice(&ineligible_two);
        let active = grade([0.0, 0.0, 10.0, 10.0, 1.0, 0.0]);
        let (out_one, _) = apply(&frame_one, &active);
        let (out_two, _) = apply(&frame_two, &active);
        for index in 0..eligible.len() {
            assert_eq!(bits(out_one[index]), bits(out_two[index]));
        }
        for index in 0..ineligible_one.len() {
            assert_eq!(
                bits(out_one[eligible.len() + index]),
                bits(ineligible_one[index])
            );
            assert_eq!(
                bits(out_two[eligible.len() + index]),
                bits(ineligible_two[index])
            );
        }
    }

    #[test]
    fn k18_base_terminal_values_clamp_and_blend_before_texture_clamp() {
        let frame = vec![[-0.5, 0.5, 1.5, 1.0], [1.2, -0.2, 0.4, 0.5]];
        let (full, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        assert_eq!(full[0][0].to_bits(), 0.0_f32.to_bits());
        assert!(full[0][1] > 0.0 && full[0][1] < 1.0);
        assert_eq!(full[0][2].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[0][3].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[1][0].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[1][1].to_bits(), 0.0_f32.to_bits());
        assert_eq!(full[1][2].to_bits(), 0.0_f32.to_bits());
        assert_eq!(full[1][3].to_bits(), 0.5_f32.to_bits());

        let (blended, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 50.0]));
        assert!(changed);
        for index in 0..frame.len() {
            for channel in 0..3 {
                let expected = 0.5_f32 * full[index][channel] + 0.5_f32 * frame[index][channel];
                assert_eq!(blended[index][channel].to_bits(), expected.to_bits());
            }
        }
        assert_eq!(blended[0][0].to_bits(), (-0.25_f32).to_bits());
        assert_eq!(blended[0][2].to_bits(), 1.25_f32.to_bits());
        assert!(all_finite_in_unit_range(full[0]));
        assert!(all_finite_in_unit_range(full[1]));
    }

    #[test]
    fn k19_full_blend_is_identity_and_partial_blend_uses_original_per_channel() {
        let frame = vec![
            [0.05, 0.3, 0.6, 1.0],
            [0.2, 0.4, 0.7, 0.75],
            [0.5, 0.5, 0.5, 1.0],
            [0.7, 0.8, 0.9, 1.0],
            [0.98, 0.99, 0.95, 1.0],
            [0.4, 0.4, 1.4, 1.0],
            [0.4, 0.4, 0.4, 0.0],
            [f32::NAN, 0.4, 0.4, 1.0],
        ];
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.4, 0.0]);
        let (full, changed) = apply(&frame, &active);
        assert!(changed);
        for index in 0..frame.len() {
            if is_eligible(&frame[index]) {
                assert!(all_finite_in_unit_range(full[index]));
            } else {
                assert_eq!(bits(full[index]), bits(frame[index]));
            }
            assert_eq!(full[index][3].to_bits(), frame[index][3].to_bits());
        }

        let identity_grade = grade([0.0, 0.0, 10.0, 10.0, 0.4, 100.0]);
        let mut identity_out = frame.clone();
        assert_eq!(
            auto_correct_frame_f32(
                crate::EffectFrameExtent::new(identity_out.len() as u32, 1),
                &mut identity_out,
                &identity_grade
            ),
            Ok(false)
        );
        for (actual, original) in identity_out.iter().zip(&frame) {
            assert_eq!(bits(*actual), bits(*original));
        }

        let blend = 0.4_f32;
        let inverse = 1.0_f32 - blend;
        let (partial, _) = apply(&frame, &grade([0.0, 0.0, 10.0, 10.0, 0.4, 40.0]));
        for index in 0..frame.len() {
            let eligible = is_eligible(&frame[index]);
            for channel in 0..3 {
                let expected = if eligible {
                    inverse * full[index][channel] + blend * frame[index][channel]
                } else {
                    frame[index][channel]
                };
                assert_eq!(partial[index][channel].to_bits(), expected.to_bits());
            }
            assert_eq!(partial[index][3].to_bits(), frame[index][3].to_bits());
        }
    }

    #[test]
    fn k20_processing_is_deterministic_and_pixel_order_independent() {
        let frame: Vec<[f32; 4]> = (0..12)
            .map(|index| {
                let red = (0.05_f32 + index as f32 * 0.071).min(0.95);
                let green = (0.08_f32 + ((index * 5) % 12) as f32 * 0.07).min(0.95);
                let blue = 0.1_f32 + ((index * 7) % 12) as f32 * 0.06;
                [red, green, blue, 0.25_f32 + ((index * 3) % 8) as f32 * 0.09]
            })
            .collect();
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.7, 0.0]);
        let (first, changed) = apply(&frame, &active);
        assert!(changed);
        let mut twice = frame.clone();
        assert_eq!(
            auto_correct_frame_f32(
                crate::EffectFrameExtent::new(twice.len() as u32, 1),
                &mut twice,
                &active
            ),
            Ok(true)
        );
        assert_eq!(bits_of_slice(&twice), bits_of_slice(&first));

        let mut permuted = vec![[0.0_f32; 4]; frame.len()];
        let mut mapping = Vec::with_capacity(frame.len());
        for old in 0..frame.len() {
            let new = (old * 5 + 2) % frame.len();
            permuted[new] = frame[old];
            mapping.push((old, new));
        }
        let (permuted_out, _) = apply(&permuted, &active);
        for (old, new) in mapping {
            assert_eq!(bits(permuted_out[new]), bits(first[old]));
        }
    }

    fn bits_of_slice(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
        pixels.iter().map(|pixel| bits(*pixel)).collect()
    }

    #[test]
    fn k21_quantile_bins_use_whole_bins_and_survive_ties_and_rounding() {
        let mut hist = [0_u64; 256];
        hist[20] = 9;
        hist[30] = 2;
        hist[200] = 89;
        assert_eq!(lower_trim_bin(&hist, 100, 10.0), 30);
        assert_eq!(upper_trim_bin(&hist, 100, 10.0), 200);

        hist = [0; 256];
        hist[20] = 2;
        hist[150] = 2;
        hist[200] = 9;
        assert_eq!(upper_trim_bin(&hist, 13, 10.0), 200);
        assert_eq!(lower_trim_bin(&hist, 13, 10.0), 20);

        hist = [0; 256];
        hist[40] = 6;
        hist[100] = 4;
        assert_eq!(lower_trim_bin(&hist, 10, 50.0), 40);
        hist = [0; 256];
        hist[100] = 4;
        hist[200] = 6;
        assert_eq!(upper_trim_bin(&hist, 10, 50.0), 200);
        assert_eq!(lower_trim_bin(&hist, 10, 50.0), 200);

        hist = [0; 256];
        let occupied = [13, 77];
        for bin in occupied {
            hist[bin] = 4;
        }
        assert_eq!(lower_trim_bin(&hist, 8, 0.0), 13);
        assert_eq!(upper_trim_bin(&hist, 8, 0.0), 77);
        hist = [0; 256];
        hist[5] = 2;
        hist[50] = 8;
        assert_eq!(lower_trim_bin(&hist, 10, 10.0), 5);

        hist = [0; 256];
        hist[30] = 1;
        hist[31] = 99;
        assert_eq!(lower_trim_bin(&hist, 100, 0.1_f32), 30);
        hist = [0; 256];
        hist[19] = 1;
        hist[20] = 1;
        hist[21] = 998;
        assert_eq!(lower_trim_bin(&hist, 1000, 0.1_f32), 20);
        hist = [0; 256];
        hist[10] = 2;
        hist[150] = 1;
        hist[151] = 1;
        hist[200] = 8;
        assert_eq!(upper_trim_bin(&hist, 12, 0.1_f32), 200);
    }

    #[test]
    fn k22_supported_paths_stay_finite_in_unit_range_even_for_extremes() {
        let frame = vec![
            [0.1, 0.2, 0.3, 1.0],
            [0.5, 0.45, 0.55, 0.75],
            [0.9, 0.85, 0.95, 0.5],
            [0.8, 0.9, 0.2, 0.25],
            [f32::MAX, f32::MIN, f32::MIN_POSITIVE, 1.0],
            [-1.0e38, 1.0e38, 0.5, 0.5],
            [0.0, 1.0, -0.0, 1.0],
            [f32::MAX, f32::MAX, f32::MAX, f32::MAX],
        ];
        let grades = [
            grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            grade([0.0, 0.0, 10.0, 10.0, 1.0, 0.0]),
            grade([0.0, 0.0, 10.0, 10.0, 1.0, 50.0]),
            grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        ];
        for active in grades {
            let (out, _) = apply(&frame, &active);
            for (pixel, original) in out.iter().zip(&frame) {
                assert!(pixel[..3].iter().all(|value| value.is_finite()));
                if active.blend_with_original() != 50.0 {
                    assert!(all_finite_in_unit_range(*pixel));
                }
                assert_eq!(pixel[3].to_bits(), original[3].to_bits());
            }
        }
    }

    #[test]
    fn k23_unsupported_restrictions_fail_closed_and_checkpoints_cancel_cleanly() {
        let frame = vec![[0.2, 0.4, 0.8, 1.0]; 8];
        let mut unchanged = frame.clone();
        let smoothing_only = grade([0.01, 0.0, 0.0, 0.0, 0.0, 100.0]);
        let error = auto_correct_frame_f32(
            crate::EffectFrameExtent::new(unchanged.len() as u32, 1),
            &mut unchanged,
            &smoothing_only,
        )
        .expect_err("nonzero smoothing needs the bounded temporal window executor");
        assert_eq!(error, AutoCorrectError::TemporalWindowRequired);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));

        // Scene detection is only a modifier of a smoothing window. Without a
        // window it is accepted as inert state and the static kernel runs.
        let scene_only = grade([0.0, 0.1, 0.0, 0.0, 0.0, 100.0]);
        assert!(!auto_correct_frame_f32(
            crate::EffectFrameExtent::new(unchanged.len() as u32, 1),
            &mut unchanged,
            &scene_only
        )
        .expect("scene-only identity is inert"));
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));
        let with_scene = grade([0.0, 0.75, 0.2, 0.15, 0.2, 35.0]);
        let without_scene = grade([0.0, 0.0, 0.2, 0.15, 0.2, 35.0]);
        let mut scene_pixels = frame.clone();
        let mut plain_pixels = frame.clone();
        assert_eq!(
            auto_correct_frame_f32(
                crate::EffectFrameExtent::new(scene_pixels.len() as u32, 1),
                &mut scene_pixels,
                &with_scene
            )
            .expect("scene-only static"),
            auto_correct_frame_f32(
                crate::EffectFrameExtent::new(plain_pixels.len() as u32, 1),
                &mut plain_pixels,
                &without_scene
            )
            .expect("static kernel")
        );
        assert_eq!(bits_of_slice(&scene_pixels), bits_of_slice(&plain_pixels));

        let both = grade([0.01, 0.1, 0.0, 0.0, 0.0, 100.0]);
        let error = auto_correct_frame_f32(
            crate::EffectFrameExtent::new(unchanged.len() as u32, 1),
            &mut unchanged,
            &both,
        )
        .expect_err("nonzero smoothing fails");
        assert_eq!(error, AutoCorrectError::TemporalWindowRequired);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));

        let active = grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let large = vec![[0.2, 0.4, 0.8, 1.0]; CHECKPOINT_STRIDE + 1];

        let mut first_attempt = large.clone();
        let mut calls = 0_usize;
        let error = apply_auto_correct_f32_controlled(
            crate::EffectFrameExtent::new(first_attempt.len() as u32, 1),
            &mut first_attempt,
            &active,
            &mut || {
                calls += 1;
                if calls == 1 {
                    Err(2_usize)
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("first checkpoint must cancel");
        assert!(matches!(error, AutoCorrectControlledError::Checkpoint(2)));
        assert_eq!(calls, 1);
        assert_eq!(bits_of_slice(&first_attempt), bits_of_slice(&large));

        let mut third_attempt = large.clone();
        let mut calls = 0_usize;
        let error = apply_auto_correct_f32_controlled(
            crate::EffectFrameExtent::new(third_attempt.len() as u32, 1),
            &mut third_attempt,
            &active,
            &mut || {
                calls += 1;
                if calls == 3 {
                    Err(3_usize)
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("pass two first checkpoint must cancel");
        assert!(matches!(error, AutoCorrectControlledError::Checkpoint(3)));
        assert_eq!(calls, 3);
        assert_eq!(bits_of_slice(&third_attempt), bits_of_slice(&large));

        let mut success = large.clone();
        let mut calls = 0_usize;
        let changed = apply_auto_correct_f32_controlled(
            crate::EffectFrameExtent::new(success.len() as u32, 1),
            &mut success,
            &active,
            &mut || {
                calls += 1;
                Ok::<(), usize>(())
            },
        )
        .expect("supported frame succeeds");
        assert!(changed);
        assert_eq!(calls, 4);
        for pixel in &success {
            assert!(all_finite_in_unit_range(*pixel));
            assert_eq!(pixel[3].to_bits(), 1.0_f32.to_bits());
        }
    }

    fn auto_correct_compile(
        effect: &crate::EffectNode,
    ) -> std::sync::Arc<crate::CompiledEffectGraph> {
        crate::compile_clip_effect_graph(
            std::slice::from_ref(effect),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("compile supported auto correct graph")
    }

    fn set_auto_correct(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        name: &str,
        value: f32,
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id(name).expect("auto correct parameter id"),
                mondrian_core::PropertyValue::Float(value),
            )
            .unwrap_or_else(|error| panic!("{name}={value} must be accepted: {error:?}"));
    }

    fn auto_correct_grade(compiled: &crate::CompiledEffectGraph) -> AutoCorrectGrade {
        let mut ops = compiled.graph().nodes.iter().filter_map(|node| match &node.kind {
            crate::EffectGraphNodeKind::UnaryEffect { op, .. }
                if matches!(op, crate::EffectRenderOp::AutoCorrect { .. }) =>
            {
                match op {
                    crate::EffectRenderOp::AutoCorrect { grade } => Some(*grade),
                    _ => None,
                }
            }
            _ => None,
        });
        let op = ops.next().expect("one auto correct unary op");
        assert!(ops.next().is_none(), "exactly one auto correct unary op");
        op
    }

    #[test]
    fn m01_property_catalog_pins_six_float_controls_metadata_units_and_steps() {
        use crate::EffectType;
        use mondrian_core::PropertyValue;

        let effect_type = EffectType::AutoCorrect;
        let definition = crate::effect_definition(&effect_type).expect("auto correct definition");
        let properties = definition.default_properties();
        assert_eq!(properties.iter().count(), 6);
        let expected = [
            (
                "temporal_smoothing",
                "时域平滑（秒）",
                0.0_f32,
                10.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::TimelineTime,
            ),
            (
                "scene_detection",
                "场景切换阈值",
                0.0_f32,
                1.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Unitless,
            ),
            (
                "trim_black",
                "修剪黑色",
                0.0_f32,
                10.0_f32,
                0.1_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
            (
                "trim_white",
                "修剪白色",
                0.0_f32,
                10.0_f32,
                0.1_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
            (
                "neutral_midtones",
                "对齐中性中间调",
                0.0_f32,
                1.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Normalized,
            ),
            (
                "blend_with_original",
                "与原始图像混合",
                0.0_f32,
                100.0_f32,
                0.0_f32,
                0.1_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
        ];
        for (index, (name, label, minimum, maximum, default, step, unit)) in
            expected.into_iter().enumerate()
        {
            let path = effect_type.property_path(name);
            let property = properties.property(&path).unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(property.descriptor.path, path);
            assert_eq!(property.descriptor.display_name, label);
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("自动校正")
            );
            assert_eq!(
                property.descriptor.ui_metadata.display_order,
                Some(index as u32),
                "catalog order must match the six-parameter order"
            );
            assert!(!property.descriptor.ui_metadata.supports_spatial);
            assert_eq!(
                property.descriptor.schema.value_type,
                mondrian_core::automation::PropertyValueType::Float
            );
            assert_eq!(property.descriptor.schema.unit, unit, "{name} unit");
            assert_eq!(
                property.descriptor.schema.default_value,
                PropertyValue::Float(default)
            );
            assert_eq!(
                property.evaluate(mondrian_core::TimelineTime::ZERO),
                PropertyValue::Float(default)
            );
            assert!(
                property.descriptor.schema.enum_options.is_empty(),
                "{name} is numeric, not an enum"
            );
            let numeric =
                property.descriptor.schema.numeric.as_ref().expect("bounded numeric property");
            assert_eq!(numeric.len(), 1, "{name} has exactly one numeric channel");
            let contract = numeric.first().expect("one numeric contract");
            assert_eq!(contract.hard_range.min, f64::from(minimum));
            assert_eq!(contract.hard_range.max, f64::from(maximum));
            assert_eq!(contract.step, Some(step));
        }
        assert!(properties.property(&effect_type.property_path("mode")).is_none());
    }

    #[test]
    fn m02_compiler_appends_for_supported_grades_preserves_its_grade_and_omits_only_for_blend_100()
    {
        use crate::EffectGraphBuildError;
        use crate::EffectType;

        let effect_type = EffectType::AutoCorrect;
        let mut effect = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        let default = auto_correct_compile(&effect);
        assert!(!default.graph().is_identity());
        assert_eq!(auto_correct_grade(&default), AutoCorrectGrade::default());

        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.0);
        set_auto_correct(&mut effect, &effect_type, "scene_detection", 0.0);
        set_auto_correct(&mut effect, &effect_type, "trim_black", 0.3);
        set_auto_correct(&mut effect, &effect_type, "trim_white", 0.25);
        set_auto_correct(&mut effect, &effect_type, "neutral_midtones", 0.2);
        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 35.0);
        let supported = auto_correct_compile(&effect);
        let expected = grade([0.0, 0.0, 0.3, 0.25, 0.2, 35.0]);
        assert_eq!(auto_correct_grade(&supported), expected);

        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 100.0);
        let identity = auto_correct_compile(&effect);
        assert!(
            identity.graph().is_identity(),
            "blend 100 must omit the op and any node"
        );
        assert!(identity.graph().nodes.iter().all(|node| !matches!(
            &node.kind,
            crate::EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::AutoCorrect { .. },
                ..
            }
        )));

        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.25);
        // A statically 100% blend is the universal identity: it declares no
        // temporal capability and emits neither the static nor temporal op even
        // with a nonzero smoothing value (and therefore needs no frame grid).
        let identity = auto_correct_compile(&effect);
        assert!(identity.graph().is_identity());
        assert!(identity.graph().nodes.iter().all(|node| !matches!(
            &node.kind,
            crate::EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::AutoCorrect { .. }
                    | crate::EffectRenderOp::AutoCorrectTemporal { .. },
                ..
            }
        )));
        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.0);
        set_auto_correct(&mut effect, &effect_type, "scene_detection", 0.5);
        let identity = auto_correct_compile(&effect);
        assert!(
            identity.graph().is_identity(),
            "scene-only detection is inert without a window even at blend 100"
        );
        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 35.0);
        set_auto_correct(&mut effect, &effect_type, "scene_detection", 0.5);
        let static_scene_only = auto_correct_compile(&effect);
        assert_eq!(
            auto_correct_grade(&static_scene_only).scene_detection(),
            0.5,
            "scene-only stays on the static op and keeps its authored field"
        );
        let mut temporal = effect.clone();
        set_auto_correct(&mut temporal, &effect_type, "temporal_smoothing", 0.25);
        let error = crate::compile_clip_effect_graph(
            std::slice::from_ref(&temporal),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect_err("nonzero smoothing without a frame grid must fail closed");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                if reason == "auto correct temporal smoothing requires the sequence frame grid"
        ));
    }

    #[test]
    fn m03_compiler_and_authoring_reject_unsupported_and_out_of_domain_values_fail_closed() {
        use crate::EffectGraphBuildError;
        use crate::EffectType;
        use mondrian_core::PropertyValue;

        let effect_type = EffectType::AutoCorrect;
        let compile_effect = |effect: &crate::EffectNode| {
            crate::compile_clip_effect_graph(
                std::slice::from_ref(effect),
                &[],
                mondrian_core::TimelineTime::ZERO,
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
        };

        // Nonzero smoothing is valid authored state, but without an owner frame
        // grid the builder fails closed instead of inventing a frame rate.
        let mut temporal =
            crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        set_auto_correct(&mut temporal, &effect_type, "temporal_smoothing", 0.01);
        let error = compile_effect(&temporal).expect_err("missing frame grid must fail closed");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                if reason == "auto correct temporal smoothing requires the sequence frame grid"
        ));
        // Scene detection alone is accepted as inert static state.
        let mut scene_only =
            crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        set_auto_correct(&mut scene_only, &effect_type, "scene_detection", 0.01);
        let scene_compiled = compile_effect(&scene_only).expect("scene-only static graph");
        let scene_grade = auto_correct_grade(&scene_compiled);
        assert_eq!(scene_grade.scene_detection(), 0.01);
        assert_eq!(scene_grade.temporal_smoothing_seconds(), 0.0);

        for (name, value) in [
            ("temporal_smoothing", -0.01),
            ("scene_detection", 1.01),
            ("trim_black", 10.01),
            ("trim_white", -0.01),
            ("neutral_midtones", 1.01),
            ("blend_with_original", 100.01),
        ] {
            let mut effect =
                crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
            let rejected = effect
                .set_static_value_by_parameter(
                    &effect_type.parameter_id(name).expect("parameter id"),
                    PropertyValue::Float(value),
                )
                .expect_err("out-of-domain authoring must be rejected");
            assert!(format!("{rejected:?}").contains(name));
        }
        let mut non_finite =
            crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        assert!(
            non_finite
                .set_static_value_by_parameter(
                    &effect_type.parameter_id("trim_black").expect("parameter id"),
                    PropertyValue::Float(f32::NAN),
                )
                .is_err(),
            "non-finite authoring must be rejected"
        );

        fn overwrite_static_value(
            value: &mut serde_json::Value,
            parameter_path_suffix: &str,
            replacement: serde_json::Value,
        ) {
            match value {
                serde_json::Value::Object(object) => {
                    let matches_parameter = object
                        .get("descriptor")
                        .and_then(|descriptor| descriptor.get("path"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|path| path.ends_with(parameter_path_suffix));
                    if matches_parameter && object.contains_key("static_value") {
                        object.insert("static_value".to_owned(), replacement);
                        return;
                    }
                    for nested in object.values_mut() {
                        overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
                    }
                }
                serde_json::Value::Array(items) => {
                    for nested in items {
                        overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
                    }
                }
                _ => {}
            }
        }

        let clean = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        for (name, value) in [
            ("temporal_smoothing", -1.0_f32),
            ("scene_detection", 2.0),
            ("trim_black", 11.0),
            ("trim_white", -1.0),
            ("neutral_midtones", 1.5),
            ("blend_with_original", 101.0),
        ] {
            let mut document = serde_json::to_value(&clean).expect("serialize");
            overwrite_static_value(
                &mut document,
                &format!("auto_correct.{name}"),
                serde_json::json!({"Float": value}),
            );
            let tampered: crate::EffectNode =
                serde_json::from_value(document).expect("reopen tampered node");
            let error =
                compile_effect(&tampered).expect_err("tampered out-of-domain value must fail");
            let matched = matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains(name) && reason.contains("outside")
            );
            assert!(
                matched,
                "{name} must be rejected by the compiler with a named range reason: {error:?}"
            );
        }
    }

    #[test]
    fn m04_definition_and_compiled_graph_are_float32_full_frame_current_frame_zero_scratch() {
        use crate::EffectType;
        use crate::{
            EffectDeterminism, EffectExecutionModes, EffectGraphNodeKind, EffectGraphTopology,
            EffectProcessingBackend, EffectResourceLifetime, EffectRoiPropagation,
            EffectStateModel, EffectTemporalInputExtent, EffectWorkingPrecision,
        };

        let effect_type = EffectType::AutoCorrect;
        let definition = crate::effect_definition(&effect_type).expect("definition");
        let contract = definition.execution_contract();
        assert_eq!(
            contract.execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
        assert_eq!(contract.state_model, EffectStateModel::Stateless);
        assert_eq!(
            contract.temporal_input,
            EffectTemporalInputExtent::UNBOUNDED,
            "the static definition floor is unbounded; each instance specialises its extent"
        );
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert_eq!(contract.resource_lifetime, EffectResourceLifetime::Frame);
        assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
        assert!(contract.execution_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));

        let effect = crate::instantiate_effect_node(effect_type).expect("instantiate");
        let compiled = auto_correct_compile(&effect);
        assert!(!compiled.graph().is_identity());
        let envelope = compiled.execution_envelope();
        assert_eq!(envelope.stages().len(), 1);
        assert_eq!(
            envelope.aggregate().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(
            envelope.aggregate().temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME,
            "the default zero-smoothing static instance narrows to the current frame"
        );
        assert_eq!(
            envelope.aggregate().roi_propagation,
            EffectRoiPropagation::FullFrame
        );
        assert!(envelope
            .admit_single_frame_backend(
                EffectProcessingBackend::Cpu,
                EffectWorkingPrecision::Float32
            )
            .is_ok());
        for node in &compiled.graph().nodes {
            if !matches!(node.kind, EffectGraphNodeKind::Source) {
                assert_eq!(
                    compiled.node_execution_modes(node.id),
                    Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
                );
                assert!(matches!(node.kind, EffectGraphNodeKind::UnaryEffect { .. }));
            }
        }
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
        let op = crate::EffectRenderOp::AutoCorrect { grade: auto_correct_grade(&compiled) };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
        assert!(matches!(
            crate::spatial_pass_for(&op),
            Some(crate::EffectGpuSpatialPass::AutoCorrect { .. })
        ));
    }

    #[test]
    fn m05_hash_shape_and_equality_are_deterministic_and_every_field_changes_identity() {
        fn op(grade: AutoCorrectGrade) -> crate::EffectRenderOp {
            crate::EffectRenderOp::AutoCorrect { grade }
        }
        fn op_hash(op: &crate::EffectRenderOp) -> u64 {
            let mut state = DefaultHasher::new();
            op.hash_signature(&mut state);
            state.finish()
        }

        let base = grade([0.0, 0.0, 0.1, 0.1, 0.0, 25.0]);
        assert_eq!(base, grade([0.0, 0.0, 0.1, 0.1, 0.0, 25.0]));
        let base_op = op(base);
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&base_op),
            178
        );
        let mut expected = DefaultHasher::new();
        178_u8.hash(&mut expected);
        base.hash(&mut expected);
        assert_eq!(op_hash(&base_op), expected.finish());
        assert_eq!(crate::EffectType::AutoCorrect.key(), "builtin.auto_correct");
        assert_eq!(crate::EffectType::AutoCorrect.display_name(), "自动校正");

        let replacements = [1.0, 1.0, 2.0, 2.0, 0.5, 100.0];
        let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 25.0];
        for (index, replacement) in replacements.into_iter().enumerate() {
            values[index] = replacement;
            let changed = grade(values);
            values = [0.0, 0.0, 0.1, 0.1, 0.0, 25.0];
            assert_ne!(base, changed, "field {index} must affect grade equality");
            assert_ne!(
                hash_of(base),
                hash_of(changed),
                "field {index} must affect grade hash"
            );
            let changed_op = op(changed);
            assert!(
                matches!(changed_op, crate::EffectRenderOp::AutoCorrect { grade } if grade == changed),
                "field {index} must change the carried render-op grade"
            );
            assert_ne!(
                op_hash(&base_op),
                op_hash(&changed_op),
                "field {index} must affect op hash"
            );
            assert_eq!(
                crate::heterogeneous_execution::effect_operation_shape_tag(&changed_op),
                178,
                "all field combinations share the AutoCorrect shape tag"
            );
        }
    }

    #[test]
    fn i01_full_frame_adjustment_dispatch_equals_public_kernel_bits_and_reports_supported() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let active = grade([0.0, 0.0, 0.2, 0.15, 0.2, 35.0]);
        let original = vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [2.0, -0.3, 0.9, 0.2],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
        ];
        let mut expected = original.clone();
        let expected_changed = auto_correct_frame_f32(
            crate::EffectFrameExtent::new(expected.len() as u32, 1),
            &mut expected,
            &active,
        )
        .expect("supported public kernel");
        let mut actual = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut actual,
            crate::adjustment::EffectRasterRegion::full_frame(4, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: active },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("full-frame adjustment dispatch");
        assert!(changed);
        assert!(expected_changed);
        assert_eq!(bits_of_slice(&actual), bits_of_slice(&expected));
    }

    #[test]
    fn i02_proper_subregion_is_unsupported_without_partial_histogram_or_publishable_change() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let original = vec![[0.2, 0.4, 0.8, 1.0]; 4];
        let mut region = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut region,
            crate::adjustment::EffectRasterRegion::new(4, 4, 0, 0, 2, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: AutoCorrectGrade::default() },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("proper subregion dispatch must not fail");
        assert!(!changed, "a global histogram must require the whole raster");
        assert_eq!(bits_of_slice(&region), bits_of_slice(&original));
    }

    #[test]
    fn i03_compiled_cpu_float32_execution_is_full_frame_and_invalid_temporal_fails_closed() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
            EffectFrameExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{
            ColorFrameAlpha, ImageSampling, PropertyValue, TimelineTime, WorkingColorSpace,
        };
        use std::convert::Infallible;

        let effect_type = EffectType::AutoCorrect;
        let mut effect = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        set_auto_correct(&mut effect, &effect_type, "trim_black", 0.2);
        set_auto_correct(&mut effect, &effect_type, "trim_white", 0.15);
        set_auto_correct(&mut effect, &effect_type, "neutral_midtones", 0.2);
        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 35.0);
        let compiled = crate::compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect("compile auto correct");
        let pixels = vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
            [0.5, 0.5, 0.5, 1.0],
        ];
        let frame = EffectFloatFrameView::new(
            EffectFrameExtent::new(4, 2),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let output = apply_compiled_effect_graph_rgba_f32(frame, &compiled, 0).expect("render");
        let mut expected = pixels.clone();
        let expected_changed = auto_correct_frame_f32(
            crate::EffectFrameExtent::new(expected.len() as u32, 1),
            &mut expected,
            &grade([0.0, 0.0, 0.2, 0.15, 0.2, 35.0]),
        )
        .expect("supported grade");
        assert!(expected_changed);
        assert_eq!(bits_of_slice(output.pixels()), bits_of_slice(&expected));

        let mut invalid = pixels.clone();
        let error = crate::adjustment::apply_render_op_f32_controlled(
            &mut invalid,
            4,
            2,
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: grade([0.2, 0.0, 0.1, 0.1, 0.0, 0.0]) },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect_err("invalid temporal state must fail rather than return identity");
        assert!(matches!(
            error,
            crate::adjustment::ControlledRenderOpF32Error::AutoCorrect(
                AutoCorrectError::TemporalWindowRequired
            )
        ));
        assert_eq!(bits_of_slice(&invalid), bits_of_slice(&pixels));
        let _ = PropertyValue::Float(0.0);
    }

    #[test]
    fn i04_gpu_admission_requires_the_full_frame_spatial_route_and_no_aux_slot() {
        use crate::{
            lower_effect_graph_node_to_gpu_point_plan, lower_effect_graph_to_gpu_plan,
            EffectGpuPlanBlocker, EffectGraphNodeKind, EffectRenderOp, EffectType,
        };
        let effect = crate::instantiate_effect_node(EffectType::AutoCorrect).expect("instantiate");
        let compiled = auto_correct_compile(&effect);
        let node_id = compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::AutoCorrect { .. }, ..
                } => Some(node.id),
                _ => None,
            })
            .expect("auto correct node id");
        for error in [
            lower_effect_graph_to_gpu_plan(&compiled).expect_err("whole point plan"),
            lower_effect_graph_node_to_gpu_point_plan(&compiled, node_id)
                .expect_err("node point plan"),
            crate::lower_effect_graph_nodes_to_gpu_plan(&compiled, &[node_id])
                .expect_err("tail point plan"),
        ] {
            assert!(
                matches!(error,EffectGpuPlanBlocker::UnsupportedOperation {node_id: rejected,op:"auto_correct"} if rejected==node_id)
            );
        }
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).expect("spatial route");
        assert!(
            matches!(pipeline.stages(), [crate::EffectGpuStage::Spatial {
            pass:crate::EffectGpuSpatialPass::AutoCorrect { grade },node_id:id
        }] if *id == node_id && *grade == auto_correct_grade(&compiled))
        );
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
    }

    #[test]
    fn i05_shape_tag_modes_and_spatial_route_preserve_static_and_temporal_boundaries() {
        use crate::{
            EffectExecutionModes, EffectProcessingBackend, EffectType, EffectWorkingPrecision,
        };

        let op =
            crate::EffectRenderOp::AutoCorrect { grade: grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]) };
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&op),
            178
        );
        let mut expected = DefaultHasher::new();
        178_u8.hash(&mut expected);
        grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]).hash(&mut expected);
        let mut actual = DefaultHasher::new();
        op.hash_signature(&mut actual);
        assert_eq!(actual.finish(), expected.finish());
        assert!(matches!(
            crate::spatial_pass_for(&op),
            Some(crate::EffectGpuSpatialPass::AutoCorrect { .. })
        ));
        let modes = crate::effect_definition(&EffectType::AutoCorrect)
            .expect("definition")
            .execution_contract()
            .execution_modes;
        for backend in [
            EffectProcessingBackend::Cpu,
            EffectProcessingBackend::Gpu,
            EffectProcessingBackend::ExternalProcessor,
        ] {
            for precision in [
                EffectWorkingPrecision::NormalizedU8,
                EffectWorkingPrecision::Float16,
                EffectWorkingPrecision::Float32,
            ] {
                let expected = backend != EffectProcessingBackend::ExternalProcessor
                    && precision == EffectWorkingPrecision::Float32;
                assert_eq!(
                    modes.contains(backend, precision),
                    expected,
                    "CPU and GPU require Float32 ({backend:?}, {precision:?})"
                );
            }
        }
        assert_eq!(
            modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert!(modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
        for field in 0..6 {
            let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 50.0];
            values[field] = match field {
                0 | 1 | 4 => 0.25,
                2 | 3 => 0.2,
                _ => 75.0,
            };
            let variant = crate::EffectRenderOp::AutoCorrect { grade: grade(values) };
            assert_eq!(
                crate::heterogeneous_execution::effect_operation_shape_tag(&variant),
                178
            );
            assert_eq!(crate::spatial_pass_for(&variant).is_some(), field != 0);
        }
    }

    #[test]
    fn i06_builtin_registration_taxonomy_and_localized_presentations_include_auto_correct() {
        use std::collections::BTreeSet;

        use crate::EffectType;

        let effect_type = EffectType::AutoCorrect;
        assert_eq!(effect_type.key(), "builtin.auto_correct");
        assert_eq!(EffectType::from_key("builtin.auto_correct"), effect_type);
        assert_eq!(effect_type.display_name(), "自动校正");
        assert_eq!(effect_type.category_path(), vec!["颜色", "调色"]);
        assert_eq!(effect_type.property_namespace(), "auto_correct");
        assert_eq!(
            effect_type.property_path("trim_black"),
            "effect.auto_correct.trim_black"
        );
        let definition = crate::effect_definition(&effect_type).expect("auto correct definition");
        assert_eq!(definition.key(), "builtin.auto_correct");
        assert_eq!(definition.display_name(), "自动校正");
        assert_eq!(definition.category_path(), ["颜色", "调色"]);

        let effect =
            crate::instantiate_effect_node(effect_type.clone()).expect("auto correct node");
        effect
            .validate_author_state()
            .expect("default Auto Correct author state validates");
        for parameter in [
            "temporal_smoothing",
            "scene_detection",
            "trim_black",
            "trim_white",
            "neutral_midtones",
            "blend_with_original",
        ] {
            let parameter_id =
                effect_type.parameter_id(parameter).expect("stable Auto Correct parameter id");
            assert_eq!(
                parameter_id.as_str(),
                format!("mondrian.effect.builtin.auto_correct.{parameter}")
            );
        }
        for (_, property) in effect.properties.iter() {
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("自动校正")
            );
        }

        let catalog = crate::effect_library_types();
        assert!(catalog.contains(&effect_type));
        let builtins = catalog
            .iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .map(EffectType::key)
            .collect::<BTreeSet<_>>();
        assert_eq!(builtins.len(), crate::EXPECTED_BUILTIN_COUNT);
        assert!(builtins.contains("builtin.auto_correct"));

        let tree = crate::effect_category_tree();
        let colors = tree.iter().find(|node| node.name == "颜色").expect("颜色 category root");
        let correction = colors
            .children
            .iter()
            .find(|node| node.name == "调色")
            .expect("颜色 / 调色 category");
        assert!(correction.effects.contains(&effect_type));
    }

    fn tt(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).expect("exact test time")
    }

    fn frame_context(
        fps: Rational,
        start: TimelineTime,
        duration: TimelineTime,
    ) -> crate::EffectFrameContext {
        crate::EffectFrameContext::new(
            fps,
            crate::EffectProjectGeometry::new(8, 2, mondrian_core::SampleAspectRatio::SQUARE)
                .expect("test geometry"),
            mondrian_core::TimelineTimeRange::new(start, duration).expect("test range"),
        )
        .expect("test frame context")
    }

    fn plan(
        fps: Rational,
        start: TimelineTime,
        duration: TimelineTime,
        time: TimelineTime,
        smoothing: f32,
    ) -> Result<AutoCorrectTemporalPlan, AutoCorrectTemporalPlanError> {
        plan_auto_correct_temporal(frame_context(fps, start, duration), time, smoothing)
    }

    fn shifts_of(plan: &AutoCorrectTemporalPlan) -> Vec<TimelineTime> {
        plan.shifts().to_vec()
    }

    fn assert_well_formed(plan: &AutoCorrectTemporalPlan) {
        assert!((1..=AUTO_CORRECT_TEMPORAL_MAX_SAMPLES).contains(&plan.shifts().len()));
        assert_eq!(plan.shifts().len(), usize::from(plan.len()));
        plan.validate().expect("well-formed plan");
        assert!(
            plan.current_index().is_some(),
            "a plan has exactly one current slot"
        );
        for pair in plan.shifts().windows(2) {
            assert!(pair[0] < pair[1], "shifts must be strictly ascending");
        }
    }

    #[test]
    fn t01_temporal_planner_resolves_bounded_symmetric_window_examples() {
        let fps24 = Rational::new(24, 1);
        let fps25 = Rational::new(25, 1);
        let fps30 = Rational::new(30, 1);
        let fps60 = Rational::new(60, 1);
        let ntsc = Rational::new(30000, 1001);

        let zero = plan(fps24, TimelineTime::ZERO, tt(10, 1), tt(5, 1), 0.0).expect("zero plan");
        assert_eq!(zero.len(), 1);
        assert_eq!(shifts_of(&zero), [TimelineTime::ZERO]);
        assert_eq!(zero.current_index(), Some(0));
        assert_well_formed(&zero);

        let tiny = plan(fps24, TimelineTime::ZERO, tt(10, 1), tt(5, 24), 0.01)
            .expect("tiny nonzero smoothing still gets ±1 frame");
        assert_eq!(
            shifts_of(&tiny),
            [tt(-1, 24), TimelineTime::ZERO, tt(1, 24)]
        );
        assert_eq!(tiny.current_index(), Some(1));
        assert_well_formed(&tiny);

        let tenth = plan(fps30, TimelineTime::ZERO, tt(1, 1), tt(1, 3), 0.1).expect("0.1 @30");
        assert_eq!(
            shifts_of(&tenth),
            [tt(-1, 30), TimelineTime::ZERO, tt(1, 30)]
        );
        assert_well_formed(&tenth);

        let half = plan(fps24, TimelineTime::ZERO, tt(20, 1), tt(10, 24), 0.5).expect("0.5 @24");
        assert_eq!(
            shifts_of(&half),
            [
                tt(-1, 4),
                tt(-1, 24),
                TimelineTime::ZERO,
                tt(1, 24),
                tt(1, 4)
            ]
        );
        assert_well_formed(&half);

        let ten = plan(fps60, TimelineTime::ZERO, tt(600, 1), tt(300, 1), 10.0).expect("10 @60");
        assert_eq!(
            shifts_of(&ten),
            [
                tt(-5, 1),
                tt(-1, 60),
                TimelineTime::ZERO,
                tt(1, 60),
                tt(5, 1)
            ]
        );
        assert_well_formed(&ten);

        let ntsc_time = tt(149 * 1001, 30000);
        let ntsc_plan = plan(ntsc, TimelineTime::ZERO, tt(10, 1), ntsc_time, 2.0).expect("NTSC");
        assert_eq!(
            shifts_of(&ntsc_plan),
            [
                tt(-29029, 30000),
                tt(-1001, 30000),
                TimelineTime::ZERO,
                tt(1001, 30000),
                tt(29029, 30000),
            ]
        );
        assert_well_formed(&ntsc_plan);

        // A nonzero owner-range start anchors the same grid shifts at t.
        let start = tt(5, 1);
        let anchored = plan(fps24, start, tt(5, 1), tt(130, 24), 0.5).expect("start-anchored");
        assert_eq!(shifts_of(&anchored), shifts_of(&half));
        assert_well_formed(&anchored);

        // A subframe output keeps t as the current sample; neighbours use exact
        // grid ticks, so the shifts are not multiples of 1/fps.
        let subframe =
            plan(fps25, TimelineTime::ZERO, tt(1, 1), tt(52, 125), 0.1).expect("subframe");
        assert_eq!(
            shifts_of(&subframe),
            [tt(-7, 125), TimelineTime::ZERO, tt(3, 125)]
        );
        assert_eq!(subframe.current_index(), Some(1));
        assert_well_formed(&subframe);

        // Five-frame owner at 24 fps: clamped targets are deduplicated and sorted.
        let short = tt(5, 24);
        let first =
            plan(fps24, TimelineTime::ZERO, short, TimelineTime::ZERO, 0.5).expect("first frame");
        assert_eq!(shifts_of(&first), [TimelineTime::ZERO, tt(1, 24), tt(1, 6)]);
        assert_eq!(first.current_index(), Some(0));
        let middle = plan(fps24, TimelineTime::ZERO, short, tt(2, 24), 0.5).expect("middle frame");
        assert_eq!(
            shifts_of(&middle),
            [
                tt(-1, 12),
                tt(-1, 24),
                TimelineTime::ZERO,
                tt(1, 24),
                tt(1, 12)
            ]
        );
        assert_eq!(middle.current_index(), Some(2));
        let last = plan(fps24, TimelineTime::ZERO, short, tt(4, 24), 0.5).expect("last frame");
        assert_eq!(
            shifts_of(&last),
            [tt(-1, 6), tt(-1, 24), TimelineTime::ZERO]
        );
        assert_eq!(last.current_index(), Some(2));
        for frame in 0..5 {
            let planned = plan(fps24, TimelineTime::ZERO, short, tt(frame, 24), 10.0)
                .expect("large W clamps to the same unique frames");
            assert!(planned.shifts().len() <= AUTO_CORRECT_TEMPORAL_MAX_SAMPLES);
            assert_well_formed(&planned);
            for shift in planned.shifts() {
                let sample_time = tt(frame, 24).checked_add(*shift).expect("sample time");
                assert!(sample_time >= TimelineTime::ZERO && sample_time < short);
            }
        }
        assert_eq!(
            shifts_of(&plan(fps24, TimelineTime::ZERO, short, tt(2, 24), 10.0).expect("clamped")),
            shifts_of(&middle)
        );

        // One-frame owner always collapses to the single current sample.
        let one = plan(
            fps24,
            TimelineTime::ZERO,
            tt(1, 24),
            TimelineTime::ZERO,
            10.0,
        )
        .expect("one frame");
        assert_eq!(one.len(), 1);
        assert_eq!(shifts_of(&one), [TimelineTime::ZERO]);

        // No wrap: the first frame only looks forward, the last only backward.
        assert!(first.shifts().iter().all(|shift| !shift.is_negative()));
        assert!(last.shifts().iter().all(|shift| shift.is_negative() || shift.is_zero()));
        for (time, planned) in [
            (TimelineTime::ZERO, &first),
            (tt(2, 24), &middle),
            (tt(4, 24), &last),
        ] {
            for shift in planned.shifts() {
                let sample_time = time.checked_add(*shift).expect("in-range sample");
                assert!(sample_time >= TimelineTime::ZERO && sample_time < short);
            }
        }
    }

    #[test]
    fn t02_temporal_planner_rejects_out_of_range_invalid_smoothing_and_overflow() {
        let fps24 = Rational::new(24, 1);
        let duration = tt(1, 1);
        for time in [tt(-1, 24), tt(1, 1), tt(25, 24)] {
            assert_eq!(
                plan(fps24, TimelineTime::ZERO, duration, time, 0.1)
                    .expect_err("time outside the half-open owner range"),
                AutoCorrectTemporalPlanError::TimeOutOfRange
            );
        }
        let start = tt(5, 1);
        for time in [tt(119, 24), tt(6, 1)] {
            assert_eq!(
                plan(fps24, start, duration, time, 0.1).expect_err("range anchored at start"),
                AutoCorrectTemporalPlanError::TimeOutOfRange
            );
        }
        for smoothing in [-0.0001, 10.0001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                plan(
                    fps24,
                    TimelineTime::ZERO,
                    duration,
                    TimelineTime::ZERO,
                    smoothing
                )
                .expect_err("invalid smoothing must be rejected by the planner"),
                AutoCorrectTemporalPlanError::SmoothingOutOfRange
            );
        }
        // Frame-grid arithmetic that cannot fit the exact TimelineTime frame
        // domain fails closed with a typed timing error, never a wrapped frame.
        let huge = Rational::new(i64::MAX, 1);
        let error = plan(huge, TimelineTime::ZERO, tt(1, 1), TimelineTime::ZERO, 10.0)
            .expect_err("overflowing frame span");
        assert!(
            matches!(error, AutoCorrectTemporalPlanError::Time(_)),
            "{error:?}"
        );
    }

    #[test]
    fn t03_temporal_plan_validation_rejects_malformed_shapes() {
        let zero = TimelineTime::ZERO;
        let minus = tt(-1, 24);
        let plus = tt(1, 24);
        let two = tt(2, 24);
        let valid = AutoCorrectTemporalPlan::new([minus, zero, plus, zero, zero], 3)
            .expect("valid three-sample plan");
        assert_eq!(valid.len(), 3);
        assert_eq!(valid.shifts(), &[minus, zero, plus]);
        assert_eq!(valid.current_index(), Some(1));
        // Trailing entries beyond len are unused and do not affect validation.
        assert!(AutoCorrectTemporalPlan::new([minus, zero, plus, two, two], 3).is_ok());
        assert_eq!(
            AutoCorrectTemporalPlan::new([zero, zero, zero, zero, zero], 1)
                .expect("single current sample")
                .shifts(),
            &[zero]
        );

        for (shifts, len) in [
            ([zero; 5], 0_u8),
            ([zero; 5], 6_u8),
            ([plus, minus, zero, zero, zero], 3_u8),
            ([minus, minus, zero, plus, zero], 4_u8),
            ([plus, plus, zero, zero, zero], 3_u8),
            ([minus, plus, two, zero, zero], 3_u8),
            ([minus, zero, zero, plus, zero], 4_u8),
            ([minus, plus, two, zero, zero], 4_u8),
        ] {
            let error = AutoCorrectTemporalPlan::new(shifts, len)
                .expect_err("malformed plan shape must be rejected");
            assert!(
                matches!(error, AutoCorrectTemporalPlanError::InvalidPlan(_)),
                "len={len}, shifts={shifts:?}: {error:?}"
            );
        }
    }

    fn histogram(entries: &[([u8; 3], u64)]) -> FrameHistogram {
        let mut histogram = FrameHistogram::default();
        for (rgb, count) in entries {
            histogram.eligible += *count;
            for (channel, value) in rgb.iter().enumerate() {
                histogram.rgb[channel][*value as usize] += *count;
            }
        }
        histogram
    }

    #[test]
    fn t04_scene_change_score_matches_hand_computed_marginal_wasserstein() {
        let mid = histogram(&[([128, 128, 128], 4)]);
        assert_eq!(scene_change_score(&mid, &mid), Some(0.0));

        let black = histogram(&[([0, 0, 0], 4)]);
        let white = histogram(&[([255, 255, 255], 7)]);
        assert_eq!(scene_change_score(&black, &white), Some(1.0));
        assert_eq!(scene_change_score(&white, &black), Some(1.0));
        assert_eq!(scene_change_score(&black, &black), Some(0.0));

        // Only the red marginal changes; the score is the average over all three.
        let cold = histogram(&[([0, 128, 0], 3)]);
        let hot = histogram(&[([255, 128, 0], 3)]);
        let score = scene_change_score(&cold, &hot).expect("score");
        assert!((score - 1.0 / 3.0).abs() < 1e-12, "{score}");

        // Red and green each move from 0 to 255; blue stays equal.
        let two = scene_change_score(
            &histogram(&[([0, 0, 128], 2)]),
            &histogram(&[([255, 255, 128], 2)]),
        )
        .expect("score");
        assert!((two - 2.0 / 3.0).abs() < 1e-12, "{two}");

        // Half-at-0 / half-at-255 vs constant 128 has W1 = 127.5 levels => 0.5.
        let split = histogram(&[([0, 0, 0], 2), ([255, 255, 255], 2)]);
        assert_eq!(scene_change_score(&split, &mid), Some(0.5));
        assert_eq!(scene_change_score(&mid, &split), Some(0.5));

        // Different eligible counts only normalise each CDF, never reweight frames.
        let half_mid = histogram(&[([128, 128, 128], 2)]);
        assert_eq!(scene_change_score(&half_mid, &mid), Some(0.0));

        // Empty histograms have no defined score and act as a barrier.
        let empty = FrameHistogram::default();
        assert_eq!(scene_change_score(&empty, &mid), None);
        assert_eq!(scene_change_score(&mid, &empty), None);
        assert_eq!(scene_change_score(&empty, &empty), None);
    }

    #[test]
    fn t05_scene_cut_rules_are_inclusive_thresholds_with_empty_barriers() {
        let low = histogram(&[([0, 0, 0], 4)]);
        let mid = histogram(&[([128, 128, 128], 4)]);
        let high = histogram(&[([255, 255, 255], 4)]);
        let empty = FrameHistogram::default();
        let run = |frames: &[FrameHistogram], current: usize, threshold: f32| {
            let mut padded = [FrameHistogram::default(); AUTO_CORRECT_TEMPORAL_MAX_SAMPLES];
            padded[..frames.len()].clone_from_slice(frames);
            contributing_run(&padded, frames.len(), current, threshold)
        };
        assert_eq!(run(&[low, mid, high], 1, 0.0), (0, 2));
        assert_eq!(run(&[low, mid, high], 1, 0.6), (0, 2));
        assert_eq!(
            run(&[low, mid, high], 1, 0.502),
            (0, 2),
            "threshold above 128/255"
        );
        assert_eq!(
            run(&[low, mid, high], 1, 0.501),
            (1, 2),
            "threshold below 128/255"
        );
        assert_eq!(run(&[low, mid, high], 1, 0.5), (1, 2));
        assert_eq!(
            run(&[low, mid, high], 1, 0.498),
            (1, 1),
            "both adjacent scores reach 0.498"
        );
        assert_eq!(run(&[low, mid, high], 0, 0.501), (0, 0));
        assert_eq!(run(&[low, mid, high], 2, 0.501), (1, 2));
        assert_eq!(run(&[low, mid, high], 2, 0.49), (2, 2));
        // scene_detection == 1 cuts only a max-score (pure 0 -> 255) boundary.
        assert_eq!(run(&[low, mid, high], 1, 1.0), (0, 2));
        assert_eq!(
            run(&[low, high, low], 1, 1.0),
            (1, 1),
            "score == threshold cuts"
        );
        let just_below_one = f32::from_bits(1.0_f32.to_bits() - 1);
        assert_eq!(run(&[low, high, low], 1, just_below_one), (1, 1));
        // Multiple cuts keep only the current frame.
        assert_eq!(run(&[low, high, low, high, low], 2, 0.6), (2, 2));
        // An empty adjacent frame is a barrier regardless of threshold.
        assert_eq!(run(&[low, empty, high], 0, 0.0001), (0, 0));
        assert_eq!(run(&[low, empty, high], 2, 0.0001), (2, 2));
        assert_eq!(run(&[low, empty, high, high, high], 2, 0.6), (2, 4));
    }

    /// Call the temporal kernel with chronological neighbours excluding the
    /// current frame inserted at `current_index`.
    fn temporal_apply(
        current: &mut [[f32; 4]],
        neighbours: &[&[[f32; 4]]],
        current_index: usize,
        grade: &AutoCorrectGrade,
    ) -> Result<bool, AutoCorrectTemporalControlledError<()>> {
        let mut slots: Vec<Option<&[[f32; 4]]>> = vec![None; neighbours.len() + 1];
        let mut source = 0_usize;
        for (index, slot) in slots.iter_mut().enumerate() {
            if index != current_index {
                *slot = Some(neighbours[source]);
                source += 1;
            }
        }
        let mut checkpoint = || Ok::<(), ()>(());
        apply_auto_correct_temporal_f32_controlled(
            current,
            &slots,
            current_index,
            grade,
            &mut checkpoint,
        )
    }

    fn oracle_frame_histogram(pixels: &[[f32; 4]]) -> ([[u64; 256]; 3], u64) {
        let mut rgb = [[0_u64; 256]; 3];
        let mut eligible = 0_u64;
        for pixel in pixels {
            let ineligible = !pixel[3].is_finite()
                || pixel[3] <= 0.0
                || pixel[..3].iter().any(|value| !value.is_finite());
            if ineligible {
                continue;
            }
            eligible += 1;
            for channel in 0..3 {
                rgb[channel][(pixel[channel].clamp(0.0, 1.0) * 255.0).round() as usize] += 1;
            }
        }
        (rgb, eligible)
    }

    fn oracle_score(
        first: &[[u64; 256]; 3],
        first_count: u64,
        second: &[[u64; 256]; 3],
        second_count: u64,
    ) -> f64 {
        let mut total = 0.0_f64;
        for channel in 0..3 {
            let mut first_cumulative = 0_u64;
            let mut second_cumulative = 0_u64;
            for bin in 0..255 {
                first_cumulative += first[channel][bin];
                second_cumulative += second[channel][bin];
                total += (first_cumulative as f64 / first_count as f64
                    - second_cumulative as f64 / second_count as f64)
                    .abs();
            }
        }
        (total / 765.0).clamp(0.0, 1.0)
    }

    fn oracle_tones(
        pooled: &[[u64; 256]; 3],
        count: u64,
        grade: &AutoCorrectGrade,
    ) -> ([f32; 3], [f32; 3], [f64; 3]) {
        let mut lower = [0.0_f32; 3];
        let mut upper = [1.0_f32; 3];
        for channel in 0..3 {
            let histogram = &pooled[channel];
            let lower_bin = if grade.trim_black() == 0.0 {
                histogram.iter().position(|sample_count| *sample_count > 0).unwrap_or(0)
            } else {
                let target = f64::from(grade.trim_black()) / 100.0 * count as f64;
                let mut cumulative = 0_u64;
                let mut selected = 255_usize;
                for (bin, sample_count) in histogram.iter().enumerate() {
                    cumulative += *sample_count;
                    if cumulative as f64 >= target {
                        selected = bin;
                        break;
                    }
                }
                selected
            };
            let upper_bin = if grade.trim_white() == 0.0 {
                histogram.iter().rposition(|sample_count| *sample_count > 0).unwrap_or(255)
            } else {
                let target = f64::from(grade.trim_white()) / 100.0 * count as f64;
                let mut tail = 0_u64;
                let mut selected = 0_usize;
                for (bin, sample_count) in histogram.iter().enumerate().rev() {
                    tail += *sample_count;
                    if tail as f64 >= target {
                        selected = bin;
                        break;
                    }
                }
                selected
            };
            lower[channel] = lower_bin as f32 / 255.0;
            upper[channel] = upper_bin as f32 / 255.0;
        }
        let mut gammas = [1.0_f64; 3];
        if grade.neutral_midtones() > 0.0 {
            let mut anchors = [0.0_f64; 3];
            let mut supported = true;
            for channel in 0..3 {
                let mut weight_total = 0.0_f64;
                let mut weighted_log = 0.0_f64;
                for (bin, sample_count) in pooled[channel].iter().enumerate() {
                    if *sample_count == 0 {
                        continue;
                    }
                    let level = bin as f64 / 255.0;
                    let t = if upper[channel] > lower[channel] {
                        ((level - f64::from(lower[channel]))
                            / (f64::from(upper[channel]) - f64::from(lower[channel])))
                        .clamp(0.0, 1.0)
                    } else {
                        level.clamp(0.0, 1.0)
                    };
                    let weight = 4.0 * t * (1.0 - t);
                    if weight > 0.0 {
                        let count = *sample_count as f64;
                        weight_total += count * weight;
                        weighted_log += count * weight * t.ln();
                    }
                }
                if weight_total > 0.0 && weighted_log.is_finite() {
                    let anchor = weighted_log / weight_total;
                    if anchor.is_finite() {
                        anchors[channel] = anchor;
                        continue;
                    }
                }
                supported = false;
                break;
            }
            if supported && !(anchors[0] == anchors[1] && anchors[1] == anchors[2]) {
                let mean = (anchors[0] + anchors[1] + anchors[2]) / 3.0;
                let strength = f64::from(grade.neutral_midtones());
                for channel in 0..3 {
                    let raw = (mean / anchors[channel]).clamp(0.25, 4.0);
                    gammas[channel] = 1.0 + strength * (raw - 1.0);
                }
            }
        }
        (lower, upper, gammas)
    }

    fn oracle_map(
        current: &[[f32; 4]],
        pooled: &[[u64; 256]; 3],
        count: u64,
        grade: &AutoCorrectGrade,
    ) -> (Vec<[f32; 4]>, bool) {
        let (lower, upper, gammas) = oracle_tones(pooled, count, grade);
        let curves: [Option<[f32; 257]>; 3] = std::array::from_fn(|channel| {
            if gammas[channel] == 1.0 {
                return None;
            }
            let mut curve = [0.0_f32; 257];
            for (index, knot) in curve.iter_mut().enumerate().skip(1).take(255) {
                *knot = ((index as f64) / 256.0).powf(gammas[channel]) as f32;
            }
            curve[256] = 1.0;
            Some(curve)
        });
        let blend = grade.blend_with_original() / 100.0;
        let mut output = current.to_vec();
        let mut changed = false;
        for pixel in &mut output {
            let eligible = pixel[3].is_finite()
                && pixel[3] > 0.0
                && pixel[0].is_finite()
                && pixel[1].is_finite()
                && pixel[2].is_finite();
            if !eligible {
                continue;
            }
            let original = [pixel[0], pixel[1], pixel[2]];
            for channel in 0..3 {
                let clamped = original[channel].clamp(0.0, 1.0);
                let t = if upper[channel] > lower[channel] {
                    ((clamped - lower[channel]) / (upper[channel] - lower[channel])).clamp(0.0, 1.0)
                } else {
                    clamped
                };
                let y = match &curves[channel] {
                    Some(curve) => {
                        let scaled = t * 256.0;
                        let index = (scaled.floor() as usize).min(255);
                        let fraction = scaled - index as f32;
                        curve[index] + (curve[index + 1] - curve[index]) * fraction
                    }
                    None => t,
                };
                let z = if blend == 0.0 {
                    y
                } else if blend == 1.0 {
                    original[channel]
                } else {
                    let inverse = 1.0 - blend;
                    inverse * y + blend * original[channel]
                };
                changed |= z.to_bits() != original[channel].to_bits();
                pixel[channel] = z;
            }
        }
        (output, changed)
    }

    fn oracle_temporal(
        current: &[[f32; 4]],
        frames: &[&[[f32; 4]]],
        current_index: usize,
        grade: &AutoCorrectGrade,
    ) -> (Vec<[f32; 4]>, bool) {
        let histograms: Vec<([[u64; 256]; 3], u64)> =
            frames.iter().map(|pixels| oracle_frame_histogram(pixels)).collect();
        if histograms[current_index].1 == 0 {
            return (current.to_vec(), false);
        }
        let threshold = f64::from(grade.scene_detection());
        let cut = |left: usize, right: usize| {
            grade.scene_detection() != 0.0
                && (histograms[left].1 == 0
                    || histograms[right].1 == 0
                    || oracle_score(
                        &histograms[left].0,
                        histograms[left].1,
                        &histograms[right].0,
                        histograms[right].1,
                    ) >= threshold)
        };
        let mut start = current_index;
        while start > 0 && !cut(start - 1, start) {
            start -= 1;
        }
        let mut end = current_index;
        while end + 1 < frames.len() && !cut(end, end + 1) {
            end += 1;
        }
        let mut pooled = [[0_u64; 256]; 3];
        let mut count = 0_u64;
        for (rgb, eligible) in &histograms[start..=end] {
            count += *eligible;
            for channel in 0..3 {
                for bin in 0..256 {
                    pooled[channel][bin] += rgb[channel][bin];
                }
            }
        }
        oracle_map(current, &pooled, count, grade)
    }

    fn sample_pixels() -> Vec<[f32; 4]> {
        vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.5, f32::INFINITY, 0.3, 1.0],
            [0.7, 0.2, 0.1, f32::NAN],
        ]
    }

    #[test]
    fn t06_single_frame_and_empty_neighbours_match_the_static_kernel_bit_for_bit() {
        let current = sample_pixels();
        let empty = vec![[0.0_f32, 0.0, 0.0, 0.0]; current.len()];
        let ineligible = vec![[f32::NAN, 0.2, 0.3, 1.0]; current.len()];
        let grades = [
            grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]),
            grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            grade([0.0, 0.0, 2.0, 3.0, 0.5, 35.0]),
            grade([0.0, 0.0, 0.5, 0.5, 1.0, 0.0]),
            grade([0.0, 0.0, 0.0, 10.0, 0.5, 100.0]),
            grade([0.0, 0.6, 0.2, 0.15, 0.2, 35.0]),
            grade([0.0, 0.0, 0.3, 0.25, 0.2, 75.0]),
        ];
        for grade in grades {
            let mut expected = current.clone();
            let expected_changed = auto_correct_frame_f32(
                crate::EffectFrameExtent::new(expected.len() as u32, 1),
                &mut expected,
                &grade,
            )
            .expect("static kernel");
            let mut actual = current.clone();
            let changed = temporal_apply(&mut actual, &[], 0, &grade).expect("single sample");
            assert_eq!(bits_of_slice(&actual), bits_of_slice(&expected));
            assert_eq!(changed, expected_changed);

            let empty_slice: &[[f32; 4]] = &empty;
            let ineligible_slice: &[[f32; 4]] = &ineligible;
            for (current_index, neighbours) in [
                (0_usize, vec![empty_slice]),
                (1, vec![ineligible_slice]),
                (1, vec![empty_slice, empty_slice]),
                (2, vec![empty_slice, ineligible_slice]),
                (0, vec![ineligible_slice, empty_slice]),
            ] {
                let mut actual = current.clone();
                let changed = temporal_apply(&mut actual, &neighbours, current_index, &grade)
                    .expect("ineligible neighbour");
                assert_eq!(
                    bits_of_slice(&actual),
                    bits_of_slice(&expected),
                    "an empty neighbour must add no statistics and must not disturb the static result"
                );
                assert_eq!(changed, expected_changed);
            }
        }
    }

    #[test]
    fn t07_temporal_kernel_pools_integer_histograms_and_matches_independent_oracle() {
        // Pooling the neighbours' raw counts extends the observed 0..255 range,
        // so the current frame is no longer stretched to its own extrema.
        let current = vec![[0.4, 0.4, 0.4, 1.0], [0.6, 0.6, 0.6, 1.0]];
        let neighbour = vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]];
        let flatten = grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut pooled = current.clone();
        assert!(
            !temporal_apply(&mut pooled, &[&neighbour], 0, &flatten).expect("pooled kernel"),
            "pooling 0..1 gives the identity base curve"
        );
        assert_eq!(bits_of_slice(&pooled), bits_of_slice(&current));
        let mut solo = current.clone();
        assert!(auto_correct_frame_f32(
            crate::EffectFrameExtent::new(solo.len() as u32, 1),
            &mut solo,
            &flatten
        )
        .expect("static kernel"));
        assert_ne!(
            bits_of_slice(&solo),
            bits_of_slice(&current),
            "without the neighbour the current frame stretches to its own extrema"
        );

        let frames: Vec<Vec<[f32; 4]>> = vec![
            vec![
                [0.0, 0.0, 0.0, 1.0],
                [0.08, 0.21, 0.42, 1.0],
                [0.3, 0.31, 0.62, 0.5],
                [0.7, 0.8, 0.9, 0.0],
                [0.11, 0.14, 0.18, 1.0],
            ],
            vec![
                [0.22, 0.35, 0.53, 1.0],
                [0.46, 0.51, 0.58, 1.0],
                [0.61, 0.64, 0.68, 0.75],
                [0.84, 0.72, 0.36, 1.0],
                [f32::NAN, 0.3, 0.2, 1.0],
            ],
            vec![
                [1.0, 0.9, 0.85, 1.0],
                [0.95, 0.55, 0.43, 1.0],
                [0.49, 0.23, 0.27, 0.2],
                [0.03, 0.05, 0.09, 1.0],
                [0.28, 0.39, 0.62, 1.0],
            ],
        ];
        let frame_refs: Vec<&[[f32; 4]]> = frames.iter().map(Vec::as_slice).collect();
        let grades = [
            grade([0.5, 0.0, 0.2, 0.15, 0.2, 35.0]),
            grade([0.5, 0.0, 0.0, 0.0, 1.0, 0.0]),
            grade([0.5, 0.3, 0.3, 0.3, 0.0, 60.0]),
            grade([0.5, 1.0, 0.0, 0.0, 0.5, 0.0]),
            grade([0.5, 0.0, 0.05, 0.4, 0.8, 25.0]),
        ];
        for grade in grades {
            let (expected, expected_changed) = oracle_temporal(&frames[1], &frame_refs, 1, &grade);
            let mut current = frames[1].clone();
            let changed = temporal_apply(&mut current, &[&frames[0], &frames[2]], 1, &grade)
                .expect("temporal kernel");
            assert_eq!(
                bits_of_slice(&current),
                bits_of_slice(&expected),
                "{grade:?}"
            );
            assert_eq!(changed, expected_changed, "{grade:?}");
            assert_eq!(
                frames[0], frame_refs[0],
                "the left neighbour is never modified"
            );
            assert_eq!(
                frames[2], frame_refs[2],
                "the right neighbour is never modified"
            );
        }

        // With scene detection disabled the pooled integer sums are order
        // invariant: reversing the chronological window changes nothing.
        let grade = grade([0.5, 0.0, 0.12, 0.18, 0.35, 40.0]);
        let mut forward = frames[1].clone();
        temporal_apply(&mut forward, &[&frames[0], &frames[2]], 1, &grade).expect("forward window");
        let mut reversed = frames[1].clone();
        temporal_apply(&mut reversed, &[&frames[2], &frames[0]], 1, &grade)
            .expect("reversed window");
        assert_eq!(bits_of_slice(&forward), bits_of_slice(&reversed));
        let mut repeated = frames[1].clone();
        temporal_apply(&mut repeated, &[&frames[0], &frames[2]], 1, &grade)
            .expect("repeated window");
        assert_eq!(bits_of_slice(&forward), bits_of_slice(&repeated));
    }

    fn flat_frame(level: f32) -> Vec<[f32; 4]> {
        vec![[level, level, level, 1.0]; 8]
    }

    fn paired_frame(first: f32, second: f32) -> Vec<[f32; 4]> {
        let mut frame = vec![[first, first, first, 1.0]; 8];
        for pixel in frame.iter_mut().skip(4) {
            *pixel = [second, second, second, 1.0];
        }
        frame
    }

    #[test]
    fn t08_temporal_kernel_scene_reset_keeps_only_the_current_run() {
        let low = flat_frame(0.0);
        let high = flat_frame(1.0);
        let empty = vec![[0.0, 0.0, 0.0, 0.0]; 8];
        let paired = paired_frame(0.2, 0.8);
        let lower_mid = flat_frame(0.4);
        let upper_mid = flat_frame(0.6);
        let trim = grade([0.5, 0.0, 0.0, 0.0, 0.0, 0.0]);

        let check = |current: &[[f32; 4]],
                     frames: &[&[[f32; 4]]],
                     current_index: usize,
                     grade: &AutoCorrectGrade| {
            let (expected, expected_changed) =
                oracle_temporal(current, frames, current_index, grade);
            let mut actual = current.to_vec();
            let neighbours: Vec<&[[f32; 4]]> = frames
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != current_index)
                .map(|(_, frame)| *frame)
                .collect();
            let changed = temporal_apply(&mut actual, &neighbours, current_index, grade)
                .expect("scene kernel");
            assert_eq!(
                bits_of_slice(&actual),
                bits_of_slice(&expected),
                "{grade:?}"
            );
            assert_eq!(changed, expected_changed, "{grade:?}");
        };

        // Both adjacent scores are exactly 0.5. At 0.5 both boundaries cut, so
        // only the current frame contributes; just above 0.5 nothing cuts and
        // all three frames pool; scene 0 also pools everything.
        let frames: [&[[f32; 4]]; 3] = [&low, &paired, &high];
        let cut_both = grade([0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
        let just_above = grade([
            0.5,
            f32::from_bits(0.5_f32.to_bits() + 1),
            0.0,
            0.0,
            0.0,
            0.0,
        ]);
        let off = grade([0.5, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut current_only = paired.clone();
        assert!(temporal_apply(&mut current_only, &[&low, &high], 1, &cut_both).expect("cut both"));
        assert_eq!(
            bits_of_slice(&current_only),
            bits_of_slice(&paired_frame(0.0, 1.0))
        );
        check(&paired, &frames, 1, &cut_both);
        check(&paired, &frames, 1, &just_above);
        check(&paired, &frames, 1, &off);
        let mut pooled = paired.clone();
        temporal_apply(&mut pooled, &[&low, &high], 1, &just_above).expect("just above");
        assert_eq!(bits_of_slice(&pooled), bits_of_slice(&paired));

        // Asymmetric cuts: 0.4 is closer to 0 than to 1, so at threshold 0.5
        // the left boundary survives and the right boundary cuts.
        let frames: [&[[f32; 4]]; 3] = [&low, &lower_mid, &high];
        check(
            &lower_mid,
            &frames,
            1,
            &grade([0.5, 0.5, 0.0, 0.0, 0.0, 0.0]),
        );
        // 0.6 is closer to 1: the left boundary cuts while the right survives.
        let frames: [&[[f32; 4]]; 3] = [&low, &upper_mid, &high];
        check(
            &upper_mid,
            &frames,
            1,
            &grade([0.5, 0.5, 0.0, 0.0, 0.0, 0.0]),
        );

        // An empty adjacent frame is a barrier; the empty current frame is
        // returned bit-unchanged before any mapping.
        let frames: [&[[f32; 4]]; 3] = [&empty, &paired, &high];
        check(
            &paired,
            &frames,
            1,
            &grade([0.5, 0.0001, 0.0, 0.0, 0.0, 0.0]),
        );
        let mut empty_current = empty.clone();
        assert!(!temporal_apply(
            &mut empty_current,
            &[&low, &high],
            1,
            &grade([0.5, 1.0, 0.2, 0.2, 0.5, 0.0])
        )
        .expect("empty current"));
        assert_eq!(bits_of_slice(&empty_current), bits_of_slice(&empty));

        // scene_detection == 1 cuts only a max-score boundary; a pure 0 -> 1
        // boundary around the current frame leaves the current frame alone.
        let frames: [&[[f32; 4]]; 3] = [&low, &high, &low];
        check(&high, &frames, 1, &grade([0.5, 1.0, 0.0, 0.0, 0.0, 0.0]));
        let mut single = high.clone();
        temporal_apply(&mut single, &[&low, &low], 1, &trim)
            .expect("scene-disabled pooled high frame");
        assert_eq!(bits_of_slice(&single), bits_of_slice(&high));
    }

    #[test]
    fn t09_temporal_kernel_cancels_at_every_checkpoint_and_rejects_bad_windows() {
        let current = sample_pixels();
        let neighbour = vec![[0.25_f32, 0.25, 0.25, 1.0]; current.len()];
        let kernel_grade = grade([0.5, 0.0, 0.25, 0.2, 0.4, 30.0]);

        // Identity short-circuits before scanning or mutating any frame.
        let identity = grade([0.0, 0.0, 0.0, 0.0, 0.0, 100.0]);
        let mut unchanged = current.clone();
        let mut calls = 0_usize;
        let window = [None, Some(neighbour.as_slice())];
        let changed = apply_auto_correct_temporal_f32_controlled(
            &mut unchanged,
            &window,
            0,
            &identity,
            &mut || {
                calls += 1;
                Ok::<(), usize>(())
            },
        )
        .expect("identity temporal kernel");
        assert!(!changed);
        assert_eq!(calls, 0);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&current));

        // A large frame crosses checkpoint boundaries inside every histogram
        // scan and the mapping sweep.
        let large_len = CHECKPOINT_STRIDE + 5;
        let large_current = vec![[0.4, 0.5, 0.6, 1.0]; large_len];
        let large_neighbour = vec![[0.1, 0.2, 0.3, 1.0]; large_len];
        let large_window = [None, Some(large_neighbour.as_slice())];
        let total_checkpoints = 8_usize; // (1 + 2) per histogram scan * 2 + 2 map chunks
        let mut success = large_current.clone();
        let mut calls = 0_usize;
        apply_auto_correct_temporal_f32_controlled(
            &mut success,
            &large_window,
            0,
            &kernel_grade,
            &mut || {
                calls += 1;
                Ok::<(), usize>(())
            },
        )
        .expect("large temporal kernel");
        assert_eq!(calls, total_checkpoints);

        for cancel_at in 1..=total_checkpoints {
            let mut attempt = large_current.clone();
            let mut calls = 0_usize;
            let error = apply_auto_correct_temporal_f32_controlled(
                &mut attempt,
                &large_window,
                0,
                &kernel_grade,
                &mut || {
                    calls += 1;
                    if calls == cancel_at {
                        Err(cancel_at)
                    } else {
                        Ok(())
                    }
                },
            )
            .expect_err("every checkpoint must propagate cancellation");
            assert!(
                matches!(error, AutoCorrectTemporalControlledError::Checkpoint(at) if at == cancel_at)
            );
            assert_eq!(calls, cancel_at);
            if cancel_at <= 7 {
                assert_eq!(
                    bits_of_slice(&attempt),
                    bits_of_slice(&large_current),
                    "cancellation before the mapping sweep must not mutate the current frame"
                );
            }
        }

        // Extent and malformed-window failures are typed and never touch pixels.
        let short = vec![[0.0, 0.0, 0.0, 1.0]; current.len() - 1];
        let mut attempt = current.clone();
        let error = temporal_apply(&mut attempt, &[&short], 0, &kernel_grade)
            .expect_err("neighbour extent mismatch");
        assert!(matches!(
            error,
            AutoCorrectTemporalControlledError::ExtentMismatch { expected, actual }
                if expected == current.len() && actual == current.len() - 1
        ));
        assert_eq!(bits_of_slice(&attempt), bits_of_slice(&current));

        let mut attempt = current.clone();
        let mut checkpoint = || Ok::<(), ()>(());
        for window in [
            Vec::<Option<&[[f32; 4]]>>::new(),
            vec![None; 6],
            vec![None, None],
            vec![Some(current.as_slice()), Some(current.as_slice())],
            vec![None, Some(current.as_slice()), None],
        ] {
            let current_index = 0;
            let error = apply_auto_correct_temporal_f32_controlled(
                &mut attempt,
                &window,
                current_index,
                &kernel_grade,
                &mut checkpoint,
            )
            .expect_err("malformed window");
            assert!(
                matches!(error, AutoCorrectTemporalControlledError::InvalidWindow(_)),
                "{error:?}"
            );
        }
        let mut checkpoint = || Ok::<(), ()>(());
        let error = apply_auto_correct_temporal_f32_controlled(
            &mut attempt,
            &[None],
            1,
            &kernel_grade,
            &mut checkpoint,
        )
        .expect_err("current index outside window");
        assert!(matches!(
            error,
            AutoCorrectTemporalControlledError::InvalidWindow(_)
        ));
        assert_eq!(bits_of_slice(&attempt), bits_of_slice(&current));
    }

    #[test]
    fn t10_temporal_capability_predicate_is_conservative_for_identity_and_invalid_values() {
        // Static W == 0 with a non-identity blend stays on the current frame.
        assert!(!is_temporal_capable(false, Some(0.0), false, Some(35.0)));
        // Static W > 0 is temporal-capable for a non-identity blend.
        assert!(is_temporal_capable(false, Some(0.5), false, Some(35.0)));
        // Animated smoothing is temporal-capable even when its value is 0.
        assert!(is_temporal_capable(true, Some(0.0), false, Some(35.0)));
        // A statically 100% blend is the universal identity: never capable.
        assert!(!is_temporal_capable(true, Some(0.5), false, Some(100.0)));
        assert!(!is_temporal_capable(false, None, false, Some(100.0)));
        assert!(!is_temporal_capable(
            false,
            Some(f32::NAN),
            false,
            Some(100.0)
        ));
        // An animated blend is not a static identity, so smoothing capability wins.
        assert!(is_temporal_capable(true, Some(0.0), true, Some(100.0)));
        assert!(!is_temporal_capable(false, Some(0.0), true, Some(100.0)));
        // Non-finite and out-of-domain static smoothing counts as capable so the
        // builder remains the fail-closed authority instead of narrowing to the
        // current frame. A non-float static smoothing is likewise conservative.
        assert!(is_temporal_capable(
            false,
            Some(f32::NAN),
            false,
            Some(35.0)
        ));
        assert!(is_temporal_capable(
            false,
            Some(f32::INFINITY),
            false,
            Some(35.0)
        ));
        assert!(is_temporal_capable(false, Some(-1.0), false, Some(35.0)));
        assert!(is_temporal_capable(false, Some(11.0), false, Some(35.0)));
        assert!(is_temporal_capable(false, None, false, Some(35.0)));
        // A non-float blend with valid zero smoothing never gains temporal
        // capability; the builder rejects the unreadable field regardless.
        assert!(!is_temporal_capable(false, Some(0.0), false, None));
    }
}

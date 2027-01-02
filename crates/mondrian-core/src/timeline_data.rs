//! Timeline-agnostic data types shared between `mondrian-timeline` and
//! `mondrian-renderer`. They keep frame lowering independent from author-model
//! traversal while allowing a separate renderer-owned compiler Module to bind
//! an immutable `Sequence` revision into a prepared execution program.
//!
//! ## Architecture (P-ARCH2)
//! - `mondrian-timeline` defines `Sequence`, `Track`, `Clip` and implements
//!   `RenderPlanSource` to project them into ordered `FlatVisualItem` values.
//! - The low-level render-plan lowering Interface consumes
//!   `&dyn RenderPlanSource` and never traverses author objects.
//! - The higher-level prepared-program compiler intentionally accepts one
//!   immutable `Sequence` revision, then publishes only the flat schedule and
//!   prepared Effect programs to repeated frame evaluation.

use crate::automation::PropertyBag;
use crate::effect_data::EffectNode;
use crate::mask_data::MaskComponent;
use crate::types::{
    AssetId, BlendMode, ClipId, Color, ColorSpace, Rational, SequenceId, TrackId,
    VideoTransitionId, WorkingColorSpace,
};
use crate::{
    BasicTitle, Result, SequenceRevision, SmpteTimecodeReference, SourceSampleTarget, TimelineTime,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ── Pure data enums (moved from mondrian-timeline) ────────────────────

/// The semantic kind of a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClipKind {
    #[default]
    Media,
    AdjustmentLayer,
    NestedSequence,
    SolidColor,
    BasicTitle,
}

/// How to interpret alpha channel in media assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AlphaInterpretation {
    /// Use the decoded association when available, otherwise use straight Alpha.
    #[default]
    Auto,
    /// Interpret RGB and Alpha as independent channels.
    Straight,
    /// Interpret stored RGB as associated with Alpha.
    Premultiplied,
    /// Treat Alpha as fully opaque.
    Ignore,
}

impl AlphaInterpretation {
    /// Whether the author explicitly requested source alpha conversion.
    /// Native and compact decode routes can retain Auto or Straight as-is.
    pub const fn requires_alpha_override(self) -> bool {
        matches!(self, Self::Premultiplied | Self::Ignore)
    }
}

/// User-selected color interpretation mode for a media asset.
///
/// `Auto` stores user intent, not a resolved color space. The active color
/// space is resolved at runtime from media metadata, detection policy, and
/// project color management settings. `Override` is the only mode that pins a
/// user-authored interpretation and must not be replaced by later auto-detect
/// improvements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MediaColorInterpretation {
    /// Resolve color interpretation automatically from media metadata and
    /// project color management policy.
    #[default]
    Auto,
    /// Use this explicit user override instead of detected media metadata.
    Override {
        /// The color space selected by the user.
        color_space: ColorSpace,
    },
}

impl MediaColorInterpretation {
    /// Returns the user override color space when this interpretation pins one.
    pub fn override_color_space(self) -> Option<ColorSpace> {
        match self {
            Self::Override { color_space } => Some(color_space),
            Self::Auto => None,
        }
    }
}

/// User-authored quantization range for encoded video samples.
///
/// This core-owned enum deliberately does not depend on FFmpeg or a decoder
/// representation. Media adapters translate it at their decode boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaSignalRange {
    /// Studio/legal-range encoded samples.
    Limited,
    /// Full-range encoded samples.
    Full,
}

/// User-selected range interpretation mode for a media asset.
///
/// `Auto` follows the current probe result. `Override` is authoritative when
/// media carries absent or incorrect range metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MediaRangeInterpretation {
    /// Follow the range resolved by media probing.
    #[default]
    Auto,
    /// Use an explicit quantization range instead of probed metadata.
    Override {
        /// The range selected by the user.
        range: MediaSignalRange,
    },
}

impl MediaRangeInterpretation {
    /// Returns the user override range when this interpretation pins one.
    pub fn override_range(self) -> Option<MediaSignalRange> {
        match self {
            Self::Override { range } => Some(range),
            Self::Auto => None,
        }
    }
}

/// Authored YCbCr coefficients, independent of RGB primaries and transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaYuvMatrix {
    /// BT.709 nonconstant luminance.
    Bt709,
    /// BT.2020 nonconstant luminance.
    Bt2020NonConstant,
    /// FCC coefficients.
    Fcc,
    /// BT.470BG / BT.601 coefficients.
    Bt470Bg,
    /// SMPTE 170M / BT.601 coefficients.
    Smpte170M,
    /// SMPTE 240M coefficients.
    Smpte240M,
}

/// Persistent correction for missing or incorrect YCbCr coefficient metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MediaMatrixInterpretation {
    /// Use decoded facts, codec sampling evidence, then authorized missing policy.
    #[default]
    Auto,
    /// Explicit coefficients; this never changes RGB primaries/transfer or range.
    Override {
        /// Selected YCbCr coefficients.
        matrix: MediaYuvMatrix,
    },
}

/// Whether an asset payload represents color-managed picture data.
///
/// This is intentionally separate from `MediaColorInterpretation`: "non-color
/// data" is an asset/workflow property, not a color-space choice in the
/// Interpret Footage dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetColorPayload {
    /// Normal picture media that participates in color management.
    #[default]
    ColorManaged,
    /// Data payload such as masks, mattes, height/normal maps, or technical
    /// textures. Color transforms must not be applied to the payload.
    NonColorData,
}

impl AssetColorPayload {
    /// Whether this payload must bypass color-managed interpretation.
    pub fn is_non_color_data(self) -> bool {
        matches!(self, Self::NonColorData)
    }
}

/// Persistent media interpretation stored on an asset library record.
///
/// This is deliberately separated from probe results. Asset records keep the
/// user's RGB color, YCbCr matrix and signal-range modes (`Auto` or `Override`) plus payload
/// kind; resolved diagnostics remain runtime data so detector/config upgrades
/// can improve Auto behavior without rewriting library state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AssetMediaInterpretation {
    /// Color interpretation intent for the asset.
    #[serde(default)]
    pub color: MediaColorInterpretation,
    /// Encoded video quantization-range intent for the asset.
    #[serde(default)]
    pub range: MediaRangeInterpretation,
    /// YCbCr coefficient intent; independent of RGB color and sample range.
    #[serde(default)]
    pub matrix: MediaMatrixInterpretation,
    /// Payload kind that decides whether color management applies at all.
    #[serde(default)]
    pub payload: AssetColorPayload,
    /// Camera RAW controls used only when the media probe admits a RAW Adapter.
    #[serde(default)]
    pub camera_raw: crate::CameraRawInterpretation,
}

/// Overrides for media asset metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct MediaInterpretation {
    #[serde(default)]
    pub color_space_override: Option<ColorSpace>,
    #[serde(default)]
    pub frame_rate_override: Option<Rational>,
    #[serde(default)]
    pub pixel_aspect_ratio_override: Option<PixelAspectRatio>,
    #[serde(default)]
    pub field_order_override: Option<FieldOrder>,
    #[serde(default)]
    pub alpha: AlphaInterpretation,
    /// Placement-local source identity used by editorial interchange.
    ///
    /// This does not own a file locator. The same physical Asset can carry a
    /// different reel/Mob identity at different editorial placements, while
    /// the Asset Library remains the sole locator authority.
    #[serde(default)]
    pub editorial_source: Option<EditorialSourceIdentity>,
}

impl MediaInterpretation {
    /// Resolve the original sample ownership onto an explicit interpretation grid.
    /// Without a frame-rate override, retain the exact source target unchanged.
    pub fn resolve_source_sample(&self, sample: SourceSampleTarget) -> Result<SourceSampleTarget> {
        Ok(if let Some(rate) = self.frame_rate_override {
            SourceSampleTarget::covering(TimelineTime::from_frame_position(
                sample.to_frame_position(rate)?,
            )?)
        } else {
            sample
        })
    }

    /// Closed picture-geometry override projection for execution Adapters.
    pub const fn picture_overrides(&self) -> crate::PictureInterpretationOverrides {
        crate::PictureInterpretationOverrides {
            pixel_aspect_ratio: self.pixel_aspect_ratio_override,
            field_order: self.field_order_override,
        }
    }
}

/// Maximum UTF-8 bytes retained for one editorial reel/tape name.
pub const MAX_EDITORIAL_REEL_NAME_BYTES: usize = 255;
/// Maximum UTF-8 bytes retained for a foreign source identity such as an AAF
/// MobID or an OTIO/XML source object identifier.
pub const MAX_EDITORIAL_EXTERNAL_SOURCE_ID_BYTES: usize = 1_024;

/// Placement-local identity carried across EDL/XML/OTIO/AAF round trips.
///
/// The value deliberately excludes file paths and URLs. External locators are
/// untrusted interchange inputs and must be resolved through the product's
/// Asset Library binding Interface before a Clip can enter author state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorialSourceIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reel_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_timecode: Option<SmpteTimecodeReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_source_id: Option<String>,
}

impl EditorialSourceIdentity {
    /// Construct a validated placement-local editorial identity.
    pub fn new(
        reel_name: Option<String>,
        source_timecode: Option<SmpteTimecodeReference>,
        external_source_id: Option<String>,
    ) -> std::result::Result<Self, EditorialSourceIdentityError> {
        let value = Self { reel_name, source_timecode, external_source_id };
        value.validate()?;
        Ok(value)
    }

    /// Validate persisted length and text-safety bounds.
    pub fn validate(&self) -> std::result::Result<(), EditorialSourceIdentityError> {
        if self.is_empty() {
            return Err(EditorialSourceIdentityError::Empty);
        }
        validate_editorial_text(
            self.reel_name.as_deref(),
            MAX_EDITORIAL_REEL_NAME_BYTES,
            EditorialSourceIdentityError::InvalidReelName,
        )?;
        validate_editorial_text(
            self.external_source_id.as_deref(),
            MAX_EDITORIAL_EXTERNAL_SOURCE_ID_BYTES,
            EditorialSourceIdentityError::InvalidExternalSourceId,
        )?;
        if self.source_timecode.is_some_and(|reference| reference.validate().is_err()) {
            return Err(EditorialSourceIdentityError::InvalidSourceTimecode);
        }
        Ok(())
    }

    /// External reel/tape name, preserved without normalization.
    pub fn reel_name(&self) -> Option<&str> {
        self.reel_name.as_deref()
    }

    /// Exact SMPTE label origin for media source time zero.
    pub const fn source_timecode(&self) -> Option<SmpteTimecodeReference> {
        self.source_timecode
    }

    /// Foreign stable source identity, such as an AAF MobID.
    pub fn external_source_id(&self) -> Option<&str> {
        self.external_source_id.as_deref()
    }

    /// Whether this value carries no external source identity at all.
    pub fn is_empty(&self) -> bool {
        self.reel_name.is_none()
            && self.source_timecode.is_none()
            && self.external_source_id.is_none()
    }
}

fn validate_editorial_text(
    value: Option<&str>,
    max_bytes: usize,
    invalid: EditorialSourceIdentityError,
) -> std::result::Result<(), EditorialSourceIdentityError> {
    if value.is_some_and(|value| {
        value.is_empty()
            || value.len() > max_bytes
            || value.chars().any(|character| character.is_control())
    }) {
        Err(invalid)
    } else {
        Ok(())
    }
}

/// Invalid placement-local editorial identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EditorialSourceIdentityError {
    /// An absent identity is represented by `None`, never by an empty value.
    #[error("editorial source identity is empty")]
    Empty,
    /// Reel names must be non-empty, bounded UTF-8 without control characters.
    #[error("editorial reel name is empty, too long, or contains control characters")]
    InvalidReelName,
    /// Foreign source identifiers must be non-empty, bounded safe text.
    #[error("editorial external source id is empty, too long, or contains control characters")]
    InvalidExternalSourceId,
    /// Source timecode must use a supported exact rate/counting combination.
    #[error("editorial source timecode has an invalid rate or counting mode")]
    InvalidSourceTimecode,
}

impl crate::AuthoringFootprint for EditorialSourceIdentity {
    fn collect_authoring_footprint(
        &self,
        collector: &mut crate::AuthoringFootprintCollector,
    ) -> std::result::Result<(), crate::AuthoringFootprintError> {
        collector.collect(&self.reel_name)?;
        collector.collect(&self.external_source_id)
    }
}

/// Closed set of authored Clip payloads.
///
/// Payload-specific data lives inside the matching variant, so a persisted
/// Clip cannot claim one kind while carrying missing or contradictory fields
/// from another kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClipContent {
    /// File-backed media with placement-local interpretation overrides.
    Media {
        asset_id: AssetId,
        #[serde(default)]
        interpretation: MediaInterpretation,
    },
    /// Effect-only layer sourced from a reusable project asset entry.
    AdjustmentLayer { asset_id: AssetId },
    /// Public output of another Sequence in the same Project.
    ///
    /// Color integration belongs to this parent-to-child placement edge, not
    /// to either Sequence node. The same child can therefore be integrated
    /// differently by different parents without mutating the child.
    NestedSequence {
        sequence_id: SequenceId,
        color_processing: NestedColorProcessing,
    },
    /// Deterministic project generator sourced from a reusable palette entry.
    SolidColor { asset_id: AssetId, color: Color },
    /// Sequence-local generated text with a closed parameter definition.
    BasicTitle { title: BasicTitle },
}

impl ClipContent {
    /// Stable discriminator for presentation and dispatch adapters.
    pub const fn kind(&self) -> ClipKind {
        match self {
            Self::Media { .. } => ClipKind::Media,
            Self::AdjustmentLayer { .. } => ClipKind::AdjustmentLayer,
            Self::NestedSequence { .. } => ClipKind::NestedSequence,
            Self::SolidColor { .. } => ClipKind::SolidColor,
            Self::BasicTitle { .. } => ClipKind::BasicTitle,
        }
    }

    /// Project Asset Library identity for asset-backed content.
    ///
    /// This includes generated palette/effect entries and therefore does not
    /// imply that the asset owns a readable external media file. Callers that
    /// need a decode/export file dependency must use [`Self::media_asset_id`].
    pub const fn library_asset_id(&self) -> Option<AssetId> {
        match self {
            Self::Media { asset_id, .. }
            | Self::AdjustmentLayer { asset_id }
            | Self::SolidColor { asset_id, .. } => Some(*asset_id),
            Self::NestedSequence { .. } | Self::BasicTitle { .. } => None,
        }
    }

    /// File-backed media identity that requires a resolved media dependency.
    pub const fn media_asset_id(&self) -> Option<AssetId> {
        match self {
            Self::Media { asset_id, .. } => Some(*asset_id),
            Self::AdjustmentLayer { .. }
            | Self::NestedSequence { .. }
            | Self::SolidColor { .. }
            | Self::BasicTitle { .. } => None,
        }
    }

    /// Nested Sequence identity when this is nested content.
    pub const fn nested_sequence_id(&self) -> Option<SequenceId> {
        match self {
            Self::NestedSequence { sequence_id, .. } => Some(*sequence_id),
            _ => None,
        }
    }

    /// Read media interpretation only for file-backed media.
    pub const fn media_interpretation(&self) -> Option<&MediaInterpretation> {
        match self {
            Self::Media { interpretation, .. } => Some(interpretation),
            _ => None,
        }
    }

    /// Mutate media interpretation only for file-backed media.
    pub fn media_interpretation_mut(&mut self) -> Option<&mut MediaInterpretation> {
        match self {
            Self::Media { interpretation, .. } => Some(interpretation),
            _ => None,
        }
    }

    /// Solid generator color when this is a solid-color payload.
    pub const fn solid_color(&self) -> Option<Color> {
        match self {
            Self::SolidColor { color, .. } => Some(*color),
            _ => None,
        }
    }

    /// Basic Title author state when this is generated text content.
    pub const fn basic_title(&self) -> Option<&BasicTitle> {
        match self {
            Self::BasicTitle { title } => Some(title),
            _ => None,
        }
    }

    /// Mutable Basic Title author state for command routing.
    pub fn basic_title_mut(&mut self) -> Option<&mut BasicTitle> {
        match self {
            Self::BasicTitle { title } => Some(title),
            _ => None,
        }
    }

    /// Fork author identities owned by this content occurrence.
    pub fn fork_author_identities(&mut self) {
        if let Self::BasicTitle { title } = self {
            title.fork_author_identities();
        }
    }
}

impl crate::AuthoringFootprint for ClipContent {
    fn collect_authoring_footprint(
        &self,
        collector: &mut crate::AuthoringFootprintCollector,
    ) -> std::result::Result<(), crate::AuthoringFootprintError> {
        match self {
            Self::BasicTitle { title } => collector.collect(title),
            Self::Media { interpretation, .. } => {
                collector.collect(&interpretation.editorial_source)
            }
            Self::AdjustmentLayer { asset_id: _ }
            | Self::NestedSequence { sequence_id: _, color_processing: _ }
            | Self::SolidColor { asset_id: _, color: _ } => Ok(()),
        }
    }
}

/// Pixel aspect ratio presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PixelAspectRatio {
    #[default]
    Square,
    D1DvNtsc,
    D1DvNtscWidescreen,
    D1DvPal,
    D1DvPalWidescreen,
    Anamorphic2x,
    HdAnamorphic1080,
    DvcproHd,
    Unknown,
}

impl PixelAspectRatio {
    /// Exact sample aspect ratio used by execution and delivery.
    pub fn exact_ratio(self) -> Option<crate::SampleAspectRatio> {
        let (numerator, denominator) = match self {
            Self::Square => (1, 1),
            Self::D1DvNtsc => (10, 11),
            Self::D1DvNtscWidescreen => (40, 33),
            Self::D1DvPal => (12, 11),
            Self::D1DvPalWidescreen => (16, 11),
            Self::Anamorphic2x => (2, 1),
            Self::HdAnamorphic1080 => (4, 3),
            Self::DvcproHd => (3, 2),
            Self::Unknown => return None,
        };
        crate::SampleAspectRatio::new(numerator, denominator)
    }

    pub fn ratio(self) -> Option<f32> {
        self.exact_ratio().map(|ratio| ratio.to_f64() as f32)
    }
}

/// Field order for interlaced media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum FieldOrder {
    #[default]
    Progressive,
    UpperFirst,
    LowerFirst,
}

/// How nested sequence color processing interacts with the parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
pub enum NestedColorProcessing {
    /// Composite in the child's authored working space, then convert exactly
    /// once into the parent working space at the placement edge.
    #[default]
    PreserveChildWorkingSpace,
    /// Evaluate the child directly in the parent working space.
    ForceParentWorkingSpace,
}

/// Which use of a Clip placement produced one execution request.
///
/// Transition endpoints retain their explicit side because querying "the
/// active Transition" again at a historical Effect time can select a different
/// editorial operation or no operation at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineClipEndpointContext {
    /// Ordinary Track-stack evaluation outside a Transition replacement.
    Ordinary,
    /// The earlier endpoint of one exact authored Transition.
    TransitionLeft {
        /// Transition whose left endpoint owns this request.
        transition_id: VideoTransitionId,
    },
    /// The later endpoint of one exact authored Transition.
    TransitionRight {
        /// Transition whose right endpoint owns this request.
        transition_id: VideoTransitionId,
    },
}

/// Stable placement identity carried from the prepared author snapshot into
/// Preview and Export execution.
///
/// `clip_time` is the current output sample. Historical requests retain this
/// placement reference and provide a different requested Clip time to the
/// prepared schedule's canonical sampling API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimelineClipExecutionRef {
    /// Sequence that owns the placement.
    pub sequence_id: SequenceId,
    /// Exact conservative author revision compiled for execution.
    pub sequence_revision: SequenceRevision,
    /// Stable Clip occurrence identity.
    pub clip_id: ClipId,
    /// Current Clip-local visual author time.
    pub clip_time: TimelineTime,
    /// Ordinary or exact Transition-endpoint context.
    pub endpoint: TimelineClipEndpointContext,
}

// ── Flat clip representation (no timeline internals) ──────────────────

/// A flattened view of an active clip for render plan construction.
///
/// This carries every field the render plan builder needs without
/// exposing `Clip`, `Track`, or `Sequence` internals.
#[derive(Debug, Clone)]
pub struct FlatActiveClip {
    pub clip_id: ClipId,
    pub content: ClipContent,
    pub is_disabled: bool,
    /// Immutable effect author snapshot for this Sequence revision.
    ///
    /// Prepared visual evaluation shares this payload across frame queries so
    /// animated parameter sampling does not clone every Property Bag.
    pub effects: Arc<[EffectNode]>,
    /// Immutable mask author snapshot for this Sequence revision.
    pub masks: Arc<[MaskComponent]>,
    /// Stable Clip-local visual author time for all Clip-owned processing.
    pub clip_time: TimelineTime,
    /// Exact source coordinate and half-open boundary ownership.
    pub source_sample: SourceSampleTarget,
    /// Affine transform matrix as 6-element array [a, c, tx, b, d, ty].
    pub transform_matrix: [f32; 6],
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub track_index: usize,
}

/// Timeline-agnostic identity of a two-input visual Transition definition.
///
/// The authoring crate owns endpoint geometry and persistence. The renderer
/// receives only this closed execution-facing discriminator, so it does not
/// need to depend on `Sequence` or author-model types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatVideoTransitionDefinition {
    /// Scene-linear, coverage-correct two-input Cross Dissolve.
    CrossDissolve,
    /// Recoverable author intent for an externally supplied definition.
    External { definition_id: String },
}

/// Immutable execution snapshot of one visual Transition definition instance.
///
/// Prepared visual evaluation shares this value across frame queries. Dynamic
/// progress and endpoint sampling remain frame-local, while definition
/// identity, parameter automation, and opaque payload are copied exactly once
/// for the owning Sequence revision.
#[derive(Debug, Clone)]
pub struct FlatVideoTransitionDefinitionSnapshot {
    /// Built-in or external definition selected by the author.
    pub definition: FlatVideoTransitionDefinition,
    /// Definition-described parameter state.
    pub properties: PropertyBag,
    /// Definition-specific non-parameter payload.
    pub params: serde_json::Value,
}

/// Exact progress coordinates for one Transition evaluation.
///
/// Keeping elapsed and duration exact until render-plan lowering avoids
/// making a floating-point sample the cache or scheduling authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FlatTransitionProgress {
    /// Exact elapsed Sequence time since the Transition range start.
    pub elapsed: TimelineTime,
    /// Exact non-zero Transition duration.
    pub duration: TimelineTime,
}

impl FlatTransitionProgress {
    /// Project exact author time for Float32 interpolation kernels.
    pub fn normalized(self) -> Option<f32> {
        self.normalized_f64().map(|value| value as f32)
    }

    /// Project the same exact author time without narrowing a Double adapter's
    /// coefficient through Float32. The rational coordinates remain authority.
    pub fn normalized_f64(self) -> Option<f64> {
        if self.duration <= TimelineTime::ZERO
            || self.elapsed.is_negative()
            || self.elapsed > self.duration
        {
            return None;
        }
        // Widen both i64 factors before multiplication. Dividing separately
        // rounded seconds can reverse two nearly equal rational times and
        // project a valid progress above one. The exact products retain their
        // ordering through the single final Float64 division; no clamp is used.
        let numerator =
            i128::from(self.elapsed.numerator()) * i128::from(self.duration.denominator());
        let denominator =
            i128::from(self.elapsed.denominator()) * i128::from(self.duration.numerator());
        let normalized = numerator as f64 / denominator as f64;
        normalized.is_finite().then_some(normalized)
    }
}

#[cfg(test)]
mod transition_progress_tests {
    use super::*;

    #[test]
    fn double_projection_preserves_rational_order_near_the_endpoint() {
        let boundary = 1_i64 << f64::MANTISSA_DIGITS;
        let progress = FlatTransitionProgress {
            elapsed: TimelineTime::new(boundary + 11, boundary + 2).expect("elapsed"),
            duration: TimelineTime::new(boundary + 10, boundary + 1).expect("duration"),
        };
        assert!(progress.elapsed < progress.duration);
        assert!(
            progress.elapsed.to_f64() / progress.duration.to_f64() > 1.0,
            "fixture separates exact ratio from independently rounded seconds"
        );
        assert_eq!(progress.normalized_f64(), Some(1.0));
        assert_eq!(progress.normalized(), Some(1.0));
    }

    #[test]
    fn both_projections_refuse_invalid_coordinates_without_clamping() {
        let time = |n| TimelineTime::new(n, 7).expect("exact time");
        for (elapsed, duration) in [(0, 0), (0, -1), (-1, 7), (8, 7)] {
            let progress =
                FlatTransitionProgress { elapsed: time(elapsed), duration: time(duration) };
            assert!(progress.normalized_f64().is_none());
            assert!(progress.normalized().is_none());
        }
        for elapsed in [0, 1, 3, 7] {
            let progress = FlatTransitionProgress { elapsed: time(elapsed), duration: time(7) };
            assert_eq!(progress.normalized_f64(), Some(elapsed as f64 / 7.0));
            assert_eq!(progress.normalized(), Some(elapsed as f32 / 7.0));
        }
    }
}

/// Input evaluation state of one flattened Transition. Deferred identities are
/// original editorial endpoints, not absent images or substitute current data.
#[derive(Debug, Clone)]
// FlatVisualItem::Transition already boxes its payload. Inline evaluated Clips
// retain the existing single allocation for the built-in path.
#[allow(clippy::large_enum_variant)]
pub enum FlatVideoTransitionInputs {
    Evaluated {
        left: FlatActiveClip,
        right: FlatActiveClip,
    },
    Deferred {
        left: ClipId,
        right: ClipId,
    },
}

impl FlatVideoTransitionInputs {
    pub fn clip_ids(&self) -> [ClipId; 2] {
        match self {
            Self::Evaluated { left, right } => [left.clip_id, right.clip_id],
            Self::Deferred { left, right } => [*left, *right],
        }
    }

    pub fn evaluated(&self) -> Option<(&FlatActiveClip, &FlatActiveClip)> {
        match self {
            Self::Evaluated { left, right } => Some((left, right)),
            Self::Deferred { .. } => None,
        }
    }
}

/// Flattened two-input visual Transition at one Sequence time.
#[derive(Debug, Clone)]
pub struct FlatVideoTransition {
    /// Stable author identity for diagnostics and future execution caches.
    pub transition_id: VideoTransitionId,
    /// Shared immutable definition and parameter snapshot.
    pub definition: Arc<FlatVideoTransitionDefinitionSnapshot>,
    /// Built-in current inputs or identities resolved by a named consumer.
    pub inputs: FlatVideoTransitionInputs,
    /// Exact normalized-progress source coordinates.
    pub progress: FlatTransitionProgress,
}

/// One ordered visual item emitted by timeline semantic evaluation.
///
/// A Transition replaces its two endpoint placements at that track position;
/// consumers must not independently composite those endpoints a second time.
#[derive(Debug, Clone)]
// Clips dominate this execution list; retaining them inline avoids one heap
// allocation per visible placement. The uncommon Transition is already boxed.
#[allow(clippy::large_enum_variant)]
pub enum FlatVisualItem {
    /// One ordinary active Clip.
    Clip(FlatActiveClip),
    /// One explicit two-input visual Transition.
    Transition(Box<FlatVideoTransition>),
}

// ── Trait for render plan sources ─────────────────────────────────────

/// Source of timeline data for building render plans.
///
/// Implemented by `Sequence` in `mondrian-timeline`. The renderer only
/// knows about this trait, never about `Sequence` itself.
pub trait RenderPlanSource {
    /// Return the ordered visual program at a given time, flattened.
    fn flat_visual_items_at(&self, time: TimelineTime) -> Result<Vec<FlatVisualItem>>;

    /// Sequence identity represented by this immutable source.
    fn source_sequence_id(&self) -> SequenceId;

    /// Exact conservative author revision represented by this source.
    fn source_sequence_revision(&self) -> SequenceRevision;

    /// Time base of the sequence.
    fn source_time_base(&self) -> Rational;

    /// Author raster of the owning Sequence.
    fn source_resolution(&self) -> crate::Resolution;

    /// Editable metadata from the selected video track at the current editorial cut.
    fn title_clip_info_at<'a>(
        &'a self,
        time: TimelineTime,
        info: crate::TitleClipInfo,
        title_assets: Option<&'a crate::TitleAssetMetadata>,
    ) -> Result<Option<&'a str>>;

    /// Find the editorial clock of the first eligible active video Clip.
    fn metadata_source_timecode_at(
        &self,
        time: TimelineTime,
        track: Option<TrackId>,
    ) -> Result<Option<crate::TitleMediaTimecodeSample>>;

    /// Find the recording clock of the first eligible active audio Component.
    fn metadata_sound_timecode_at(
        &self,
        time: TimelineTime,
        track: Option<TrackId>,
        title_assets: &crate::TitleAssetMetadata,
    ) -> Result<Option<crate::TitleSoundTimecodeSample>>;

    /// Timecode origin and counting convention of the owner Sequence.
    fn source_timeline_display(&self) -> crate::TimelineDisplaySettings;

    /// Sample a media Clip's editorial timecode without materializing its pixels.
    fn sample_title_media_timecode(
        &self,
        clip_id: ClipId,
        sequence_time: TimelineTime,
        retime: crate::VisualSourceRetime,
    ) -> Result<Option<crate::TitleMediaTimecodeSample>>;

    /// Linear-light working color space in which clip effects execute.
    fn source_working_color_space(&self) -> WorkingColorSpace;

    /// Whether to auto tone-map media to the working color space.
    fn auto_tone_map_media(&self) -> bool;
}

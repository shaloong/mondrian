//! 效果节点抽象

mod advanced_lightning;
mod anaglyph_stereo;
mod authoring;
mod calculations;
mod camera_lens_blur;
mod card_dance;
mod caustics;
mod clean_plate;
mod dead_pixel_fixer;
pub(crate) mod denoise;
mod environment_map;
mod film_damage;
mod foam;
pub(crate) mod identity;
mod light_rays;
mod lighting_effects;
mod liquify;
mod object_removal;
mod paint;
mod radio_waves;
mod shatter;
mod surface_scene;
pub(crate) use camera_lens_blur::depth::{uses_source_z, DEPTH_SOURCE_KEYS};
pub(crate) use caustics::legacy_caustics_properties;
pub(crate) use radio_waves::legacy_radio_waves_properties;
mod clip_motion;
mod point_tracker;
mod scribble;
mod set_channels;
mod stabilizer;
mod surface_map;
pub(crate) mod timewarp;
mod vector_blur;
pub mod vector_motion;
mod write_on;

use crate::execution::{CustomEffectFloatRenderProcessor, CustomEffectRenderProcessor};
use crate::extension_contract::{
    effect_extension_is_library_visible, record_extension_runtime_failure, EffectExtensionContract,
};
use crate::graph::{CompiledEffectGraph, EffectGraphBuilderState, EffectRenderGraph};
use crate::lut::{Lut3D, LutPreparationCache};
use crate::mask::MaskComponent;
use crate::{
    EffectExecutionContract, EffectExecutionContractViolation, EffectGraphTopology,
    EffectResourceLifetime, EffectRoiPropagation,
};
pub(crate) use authoring::{accept_legacy_twirl_angle, legacy_lens_flare_properties};
#[cfg(test)]
use mondrian_core::NormalizedCurvePoint;
use mondrian_core::{
    automation::{
        AnimatablePropertyUiMetadata, AnimatedProperty, AnimationChannelValue, NormalizedCurve,
        ParameterCacheImpact, ParameterEnumOption, ParameterInvalidValuePolicy,
        ParameterNumericContract, ParameterNumericRange, ParameterResourceReference, ParameterUnit,
        PropertyBag, PropertyDescriptor, PropertyValue,
    },
    types::{Color, ColorSpace, EffectId, WorkingColorSpace},
    FrameRounding, ParameterBytes, ParameterId, Rational, SampleAspectRatio, TimelineTime,
    TimelineTimeRange,
};
// Re-export effect data types from mondrian-core.
pub use mondrian_core::effect_data::{namespaced_effect_path, EffectNode, EffectType};

pub(crate) const GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS: u32 = 30000;
pub(crate) const SHARPEN_BLUR_RADIUS_PIXELS: f32 = 1.0;
const OPAQUE_EFFECT_EVALUATOR_BASE_CHARGE_BYTES: usize = 512;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock, RwLock,
    },
};

/// Full, zero-offset owner project window, independent of any image raster.
///
/// A project window describes coordinates, not an allocation. Raster capacity
/// and native image-bound limits must be checked against the actual image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "EffectProjectGeometryWire")]
pub struct EffectProjectGeometry {
    width: u32,
    height: u32,
    pixel_aspect_ratio: SampleAspectRatio,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectProjectGeometryWire {
    width: u32,
    height: u32,
    pixel_aspect_ratio: SampleAspectRatio,
}

/// Invalid owner project coordinates, rejected before provider preparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectProjectGeometryError {
    /// A full project window must have positive pixel dimensions.
    #[error("effect project window must have positive dimensions")]
    EmptyExtent,
    /// Deserialized sample ratios must satisfy the same rule as constructed ones.
    #[error("effect project sample aspect ratio must be positive")]
    InvalidPixelAspectRatio,
}

impl EffectProjectGeometry {
    /// Bind the complete project window. Partial or offset windows are not admitted.
    pub fn new(
        width: u32,
        height: u32,
        pixel_aspect_ratio: SampleAspectRatio,
    ) -> Result<Self, EffectProjectGeometryError> {
        if width == 0 || height == 0 {
            return Err(EffectProjectGeometryError::EmptyExtent);
        }
        // SampleAspectRatio itself is deserializable. Revalidate and reduce it
        // here so malformed external state cannot enter the execution contract.
        let pixel_aspect_ratio = SampleAspectRatio::new(
            pixel_aspect_ratio.numerator(),
            pixel_aspect_ratio.denominator(),
        )
        .ok_or(EffectProjectGeometryError::InvalidPixelAspectRatio)?;
        Ok(Self { width, height, pixel_aspect_ratio })
    }

    /// Project width in pixels, unrelated to staging image width.
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Project height in pixels, unrelated to staging image height.
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Exact project sample aspect ratio.
    pub const fn pixel_aspect_ratio(self) -> SampleAspectRatio {
        self.pixel_aspect_ratio
    }

    /// Full canonical extent, lowered only at the spatial ABI boundary.
    pub fn canonical_size(self) -> [f64; 2] {
        [
            f64::from(self.width) * self.pixel_aspect_ratio.to_f64(),
            f64::from(self.height),
        ]
    }
}

impl TryFrom<EffectProjectGeometryWire> for EffectProjectGeometry {
    type Error = EffectProjectGeometryError;

    fn try_from(value: EffectProjectGeometryWire) -> Result<Self, Self::Error> {
        Self::new(value.width, value.height, value.pixel_aspect_ratio)
    }
}

/// Exact sequence facts needed by effects that execute in a frame-based ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectFrameContext {
    frame_rate: Rational,
    project_geometry: EffectProjectGeometry,
    available_range: TimelineTimeRange,
}

/// An owner range cannot be represented as a frame-based effect contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectFrameContextError {
    /// The sequence frame rate must be positive.
    #[error("effect frame rate must be positive")]
    InvalidFrameRate,
    /// The effect owner needs a nonempty available interval.
    #[error("effect frame range is empty")]
    EmptyRange,
    /// Exact interval conversion failed.
    #[error("effect frame range cannot be mapped to its sequence grid: {0}")]
    Time(#[from] mondrian_core::TimelineTimeError),
}

impl EffectFrameContext {
    /// Bind one exact half-open owner range to a validated sequence grid.
    pub fn new(
        frame_rate: Rational,
        project_geometry: EffectProjectGeometry,
        available_range: TimelineTimeRange,
    ) -> Result<Self, EffectFrameContextError> {
        if frame_rate.num <= 0 || frame_rate.den <= 0 {
            return Err(EffectFrameContextError::InvalidFrameRate);
        }
        if available_range.is_empty() {
            return Err(EffectFrameContextError::EmptyRange);
        }
        let value = Self { frame_rate, project_geometry, available_range };
        value.available_frames()?;
        Ok(value)
    }

    /// Sequence frame rate as an exact rational.
    pub const fn frame_rate(self) -> Rational {
        self.frame_rate
    }

    /// Exact width-to-height ratio of a sample.
    pub const fn pixel_aspect_ratio(self) -> SampleAspectRatio {
        self.project_geometry.pixel_aspect_ratio()
    }

    /// Immutable owner window used by project-aware providers and reuse identity.
    pub const fn project_geometry(self) -> EffectProjectGeometry {
        self.project_geometry
    }

    /// Half-open availability interval in the effect owner's time domain.
    pub const fn available_range(self) -> TimelineTimeRange {
        self.available_range
    }

    /// Inclusive frame coordinates covering the entire half-open owner interval.
    /// The first frame may begin before the interval when the owner starts between frames.
    pub fn available_frames(self) -> Result<(i64, i64), EffectFrameContextError> {
        let first = self
            .available_range
            .start
            .to_frame_position(self.frame_rate, FrameRounding::Floor)?
            .frame;
        let last = self
            .available_range
            .end()?
            .to_frame_position(self.frame_rate, FrameRounding::Ceil)?
            .frame
            .checked_sub(1)
            .ok_or(mondrian_core::TimelineTimeError::Overflow)?;
        Ok((first, last))
    }

    /// Lower an exact owner time to the OpenFX-style double frame coordinate.
    pub fn frame_coordinate(self, time: TimelineTime) -> f64 {
        time.to_frame_coordinate(self.frame_rate)
            .expect("EffectFrameContext validates its immutable frame rate on construction")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EffectEvalContext {
    pub time: TimelineTime,
    /// Sequence working identity used by scene-linear effect algorithms.
    pub working_color_space: WorkingColorSpace,
    /// Explicit frame-grid facts; absent only for standalone effect evaluation.
    pub frame_context: Option<EffectFrameContext>,
}

/// Recovery owner for one unresolved effect resource.
///
/// The distinction prevents production callers from polling immutable author
/// errors as though the outside world could repair them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectResourceRecovery {
    /// The authored effect must change before preparation can succeed.
    AuthorEdit,
    /// The authored intent is valid and an external change may make the same
    /// immutable state executable.
    ExternalChange,
}

/// Failure to turn an enabled authored effect into an executable render graph.
///
/// Enabled effects never silently degrade to identity. Callers may present the
/// error, disable or repair the effect explicitly, or abort export.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectGraphBuildError {
    /// An external Transition cannot be compiled for its actual author identity.
    #[error("video Transition {transition_id} definition `{definition_key}`: {reason}")]
    VideoTransitionDefinition {
        definition_key: String,
        transition_id: mondrian_core::VideoTransitionId,
        reason: String,
    },
    /// The project references an effect key that has no registered definition.
    #[error("effect `{effect_key}` ({effect_id}) has no registered definition")]
    DefinitionUnavailable {
        effect_key: String,
        effect_id: EffectId,
    },
    /// A definition exists for authoring/serialization but has no evaluator.
    #[error("effect `{effect_key}` ({effect_id}) has no executable render graph")]
    EvaluationUnsupported {
        effect_key: String,
        effect_id: EffectId,
    },
    /// The registered effect definition cannot execute in the current process.
    #[error("effect runtime `{effect_key}` ({effect_id}) is unavailable")]
    RuntimeUnavailable {
        effect_key: String,
        effect_id: EffectId,
    },
    /// A required resource is unbound, unreadable, or invalid.
    #[error(
        "effect `{effect_key}` ({effect_id}) cannot resolve resource `{parameter_id}`: {reason}"
    )]
    ResourceUnavailable {
        effect_key: String,
        effect_id: EffectId,
        parameter_id: ParameterId,
        recovery: EffectResourceRecovery,
        reason: String,
    },
    /// The definition has not admitted any processing backend.
    #[error("effect `{effect_key}` ({effect_id}) has no admitted execution backend")]
    ExecutionContractUnavailable {
        effect_key: String,
        effect_id: EffectId,
    },
    /// A prepared-program resource contract was paired with a frame evaluator.
    #[error("effect `{effect_key}` ({effect_id}) requires a prepared resource evaluator")]
    ResourcePreparationUnsupported {
        effect_key: String,
        effect_id: EffectId,
    },
    /// A required typed visual source has no authored address.
    #[error("effect `{effect_key}` ({effect_id}) has no visual source `{parameter_id}` for auxiliary slot {slot}")]
    MissingAuxiliaryInput {
        effect_key: String,
        effect_id: EffectId,
        parameter_id: ParameterId,
        slot: u32,
    },
    /// Authored parameter schemas do not exactly match the bound definition.
    #[error("effect `{effect_key}` ({effect_id}) has invalid author state: {reason}")]
    InvalidAuthorState {
        effect_key: String,
        effect_id: EffectId,
        reason: String,
    },
    /// The closed grade authoring DAG is invalid before Definition binding.
    #[error("grade graph rooted at {output_node_id} has invalid author state: {reason}")]
    GradeGraphInvalidAuthorState {
        /// Stable selected output identity from the authored graph.
        output_node_id: mondrian_core::GradeGraphNodeId,
        reason: String,
    },
    /// A frame evaluator emitted topology beyond its declared contract.
    #[error("effect `{effect_key}` ({effect_id}) violated its graph topology contract")]
    TopologyContractViolation {
        effect_key: String,
        effect_id: EffectId,
    },
    /// The emitted graph or prepared dependency is more demanding than the
    /// definition-owned execution contract.
    #[error("effect `{effect_key}` ({effect_id}) violated its execution contract: {violation}")]
    ExecutionContractViolation {
        effect_key: String,
        effect_id: EffectId,
        violation: Box<EffectExecutionContractViolation>,
    },
    /// Sequential temporal, ROI, state, or lifetime contracts cannot be
    /// represented. A heterogeneous backend chain is valid and is retained in
    /// its ordered execution envelope.
    #[error("effect stack execution contract is invalid: {reason}")]
    InvalidExecutionContract { reason: String },
    /// Definitions changed while one immutable stack was being bound.
    #[error("effect definition registry changed during preparation ({before} -> {after})")]
    DefinitionRegistryChanged {
        /// Revision sampled before definition/resource binding.
        before: u64,
        /// Revision sampled after initial graph validation.
        after: u64,
    },
    /// Third-party evaluator code panicked while producing its graph.
    #[error("effect graph builder `{effect_key}` ({effect_id}) panicked")]
    BuilderPanicked {
        effect_key: String,
        effect_id: EffectId,
    },
    /// The produced graph violated graph or color-domain invariants.
    #[error("compiled effect graph is invalid")]
    InvalidGraph,
}

impl EffectGraphBuildError {
    /// Report whether unchanged author state may recover after an external
    /// dependency changes.
    ///
    /// This is intended for a low-frequency dependency observer, never for a
    /// per-frame retry loop.
    #[must_use]
    pub const fn dependency_refresh_retryable(&self) -> bool {
        matches!(
            self,
            Self::ResourceUnavailable {
                recovery: EffectResourceRecovery::ExternalChange,
                ..
            }
        )
    }
}

/// Fallible graph builder shared by built-in and external effect definitions.
pub type EffectGraphBuilder = Arc<
    dyn Fn(
            &EffectNode,
            EffectEvalContext,
            &mut EffectGraphBuilderState,
        ) -> Result<(), EffectGraphBuildError>
        + Send
        + Sync,
>;
/// Lower a custom effect instance into backend parameters.
///
/// `Ok(None)` is an intentional identity result, such as a zero-strength
/// processor. Missing resources or invalid state must return `Err`.
pub type EffectRenderParamsBuilder = Arc<
    dyn Fn(
            &EffectNode,
            EffectEvalContext,
        ) -> Result<Option<serde_json::Value>, EffectGraphBuildError>
        + Send
        + Sync,
>;
pub type EffectCacheKeyBuilder =
    Arc<dyn Fn(&EffectNode, EffectEvalContext) -> Option<String> + Send + Sync>;

mod transition_definition;
pub use transition_definition::{
    instantiate_video_transition_definition, prepare_video_transition_evaluator,
    video_transition_library_definitions, EffectTransitionEvalContext,
    EffectTransitionRenderParamsBuilder, PreparedVideoTransitionEvaluator,
};

/// One immutable dependency retained by a prepared effect evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EffectResourceDependency {
    /// A parsed `.cube` file identified by its complete semantic payload.
    CubeLut {
        /// Author-resolved source path.
        path: PathBuf,
        /// Stable fingerprint of the complete parsed LUT semantics.
        semantic_fingerprint: [u8; 32],
    },
    /// Definition-owned immutable resource identity.
    ///
    /// The provider must re-register its definition when this identity changes.
    /// Registration advances the global definition revision and invalidates
    /// prepared programs conservatively.
    ExtensionManaged {
        /// Stable provider-defined resource key.
        identity: String,
    },
    /// An external ICC profile frozen by its complete contents.
    IccProfile {
        path: PathBuf,
        fingerprint: mondrian_core::display_calibration::IccProfileFingerprint,
    },
    /// External configuration and LUT resources frozen in a Custom OCIO project.
    ProjectOcio {
        /// Exact engine that must still resolve the pinned configuration.
        engine: Arc<mondrian_core::ColorEngine>,
        /// Fingerprint of the complete pinned project identity.
        semantic_fingerprint: [u8; 32],
    },
}

impl EffectResourceDependency {
    pub(crate) fn project_ocio(engine: &mondrian_core::ColorEngine) -> Result<Self, String> {
        let identity = serde_json::to_vec(engine).map_err(|error| {
            format!("cannot encode the pinned OCIO project dependency: {error}")
        })?;
        Ok(Self::ProjectOcio {
            engine: Arc::new(engine.clone()),
            semantic_fingerprint: Sha256::digest(&identity).into(),
        })
    }
}

/// Evaluator and immutable dependencies produced once during preparation.
#[derive(Clone)]
pub struct PreparedEffectEvaluator {
    evaluator: EffectGraphBuilder,
    dependencies: Vec<EffectResourceDependency>,
    retained_resource_bytes: usize,
    named_image_inputs: Option<Arc<crate::EffectProcessorNamedInputBinding>>,
}

impl PreparedEffectEvaluator {
    /// Bind a frame evaluator without immutable dependencies.
    pub fn new(evaluator: EffectGraphBuilder) -> Self {
        Self {
            evaluator,
            dependencies: Vec::new(),
            retained_resource_bytes: 0,
            named_image_inputs: None,
        }
    }

    /// Retain one dependency in the prepared program identity.
    pub fn with_dependency(mut self, dependency: EffectResourceDependency) -> Self {
        self.dependencies.push(dependency);
        self
    }

    /// Add conservative logical bytes for immutable resources captured by the
    /// evaluator.
    ///
    /// This charge is used by Prepared Program cache admission. It is not
    /// allocator or process-resident-memory evidence.
    pub fn with_retained_resource_bytes(mut self, retained_bytes: usize) -> Self {
        self.retained_resource_bytes = self.retained_resource_bytes.saturating_add(retained_bytes);
        self
    }

    pub(crate) fn evaluator(&self) -> &EffectGraphBuilder {
        &self.evaluator
    }

    pub(crate) fn named_image_inputs(&self) -> Option<&crate::EffectProcessorNamedInputBinding> {
        self.named_image_inputs.as_deref()
    }

    pub(crate) fn dependencies(&self) -> &[EffectResourceDependency] {
        &self.dependencies
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(OPAQUE_EFFECT_EVALUATOR_BASE_CHARGE_BYTES)
            .saturating_add(
                self.dependencies
                    .capacity()
                    .saturating_mul(std::mem::size_of::<EffectResourceDependency>()),
            )
            .saturating_add(
                self.dependencies
                    .iter()
                    .map(effect_resource_dependency_retained_bytes)
                    .fold(0_usize, usize::saturating_add),
            )
            .saturating_add(self.retained_resource_bytes)
            .saturating_add(self.named_image_inputs.as_ref().map_or(0, |_| {
                std::mem::size_of::<crate::EffectProcessorNamedInputBinding>()
                    .saturating_add(2 * std::mem::size_of::<usize>())
            }))
    }
}

pub(crate) fn effect_resource_dependency_retained_bytes(
    dependency: &EffectResourceDependency,
) -> usize {
    match dependency {
        EffectResourceDependency::CubeLut { path, .. }
        | EffectResourceDependency::IccProfile { path, .. } => path.as_os_str().len(),
        EffectResourceDependency::ExtensionManaged { identity } => identity.capacity(),
        EffectResourceDependency::ProjectOcio { engine, .. } => {
            serde_json::to_vec(engine.as_ref()).map_or(0, |identity| identity.len())
        }
    }
}

/// Owner-scoped immutable resource preparation seam.
///
/// The context may be used only while building a `PreparedEffectEvaluator`.
/// Evaluators retain the returned immutable resource `Arc`, never this
/// borrowed context or its cache owner.
#[derive(Clone, Copy)]
pub struct EffectPreparationContext<'a> {
    lut_cache: &'a LutPreparationCache,
    image_inputs: &'a [PreparedEffectImageInputs],
    color_engine: Option<&'a mondrian_core::ColorEngine>,
}

impl<'a> EffectPreparationContext<'a> {
    pub const fn new(lut_cache: &'a LutPreparationCache) -> Self {
        Self { lut_cache, image_inputs: &[], color_engine: None }
    }

    /// Borrow compiler-selected factory metadata for this preparation only.
    /// Returned evaluators retain immutable selections, never this context.
    pub const fn with_image_inputs(mut self, inputs: &'a [PreparedEffectImageInputs]) -> Self {
        self.image_inputs = inputs;
        self
    }

    /// Bind immutable effect resources to the exact color engine of the render owner.
    pub const fn with_project_color_engine(
        lut_cache: &'a LutPreparationCache,
        color_engine: &'a mondrian_core::ColorEngine,
    ) -> Self {
        Self {
            lut_cache,
            image_inputs: &[],
            color_engine: Some(color_engine),
        }
    }

    pub(crate) const fn image_inputs(self) -> &'a [PreparedEffectImageInputs] {
        self.image_inputs
    }

    /// Exact project color engine when this preparation is render-owner scoped.
    pub const fn color_engine(self) -> Option<&'a mondrian_core::ColorEngine> {
        self.color_engine
    }

    /// Prepare one external `.cube` LUT through the caller-owned bounded cache.
    pub fn prepare_cube_lut(
        self,
        path: &std::path::Path,
    ) -> mondrian_core::Result<Arc<PreparedLut3D>> {
        self.lut_cache.load_cube(path)
    }
}

/// Prepare immutable resources and bind one effect evaluator.
pub type EffectGraphPreparer = Arc<
    dyn for<'a> Fn(
            &EffectNode,
            WorkingColorSpace,
            EffectPreparationContext<'a>,
        ) -> Result<PreparedEffectEvaluator, EffectGraphBuildError>
        + Send
        + Sync,
>;

/// Cross-call reuse contract for one effect operation or compiled subtree.
///
/// This is execution evidence, not merely a cache hint: callers must never
/// construct a reusable key for [`Self::Uncacheable`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EffectCachePolicy {
    /// Equal input pixels and parameters reproduce equal output.
    #[default]
    Deterministic,
    /// Output additionally depends on the explicit frame seed.
    FrameDependent,
    /// The operation cannot promise reproducible output across invocations.
    Uncacheable,
}

impl EffectCachePolicy {
    pub(crate) const fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Uncacheable, _) | (_, Self::Uncacheable) => Self::Uncacheable,
            (Self::FrameDependent, _) | (_, Self::FrameDependent) => Self::FrameDependent,
            (Self::Deterministic, Self::Deterministic) => Self::Deterministic,
        }
    }

    /// Whether a caller may create a key that can be reused by a later
    /// invocation.
    pub const fn permits_cross_call_reuse(self) -> bool {
        !matches!(self, Self::Uncacheable)
    }

    /// Whether a reusable key must include the explicit frame seed.
    pub const fn requires_frame_seed(self) -> bool {
        matches!(self, Self::FrameDependent)
    }
}

/// Color domain in which an effect consumes or produces pixel values.
///
/// RGB domains are explicit so the render planner can insert stock-OCIO
/// processors instead of silently evaluating display- or log-referred math in
/// the scene-linear working space. Data and alpha/mask payloads are deliberately
/// non-convertible color domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "domain", rename_all = "snake_case")]
pub enum EffectColorDomain {
    /// The sequence's scene-linear RGB working space.
    SceneLinearRgb,
    /// A named log or perceptual RGB encoding resolved through OCIO.
    LogPerceptualRgb {
        /// Exact OCIO-backed color-space identity used by the effect.
        color_space: ColorSpace,
    },
    /// Linear-light RGB in an explicit display-primary space.
    DisplayLinearRgb {
        /// Exact linear display-primary color-space identity.
        color_space: ColorSpace,
    },
    /// Display-encoded RGB in an explicit output color space.
    DisplayEncodedRgb {
        /// Exact encoded display/output color-space identity.
        color_space: ColorSpace,
    },
    /// Non-color data such as depth, normals, or motion vectors.
    Data,
    /// A scalar alpha or mask payload.
    AlphaMask,
}

impl EffectColorDomain {
    /// Whether this domain represents color-managed RGB values.
    pub const fn is_rgb(self) -> bool {
        matches!(
            self,
            Self::SceneLinearRgb
                | Self::LogPerceptualRgb { .. }
                | Self::DisplayLinearRgb { .. }
                | Self::DisplayEncodedRgb { .. }
        )
    }
}

/// Input and output color-domain contract for one effect operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectColorDomainContract {
    /// Domain required at the operation input.
    pub input: EffectColorDomain,
    /// Domain produced by the operation output.
    pub output: EffectColorDomain,
}

impl EffectColorDomainContract {
    /// Declare an effect that preserves one processing domain.
    pub const fn preserving(domain: EffectColorDomain) -> Self {
        Self { input: domain, output: domain }
    }

    /// Scene-linear preserving contract used by built-in working-domain ops.
    pub const SCENE_LINEAR: Self = Self::preserving(EffectColorDomain::SceneLinearRgb);
}

impl Default for EffectColorDomainContract {
    fn default() -> Self {
        Self::SCENE_LINEAR
    }
}

/// One immutable, prepared LUT payload shared by every evaluated frame graph.
///
/// The semantic fingerprint is computed once when the resource enters a
/// prepared program. Graph signatures therefore never clone or hash the full
/// cube table on the frame path.
#[derive(Debug, Clone)]
pub struct PreparedLut3D {
    lut: Arc<Lut3D>,
    semantic_fingerprint: [u8; 32],
}

impl PartialEq for PreparedLut3D {
    fn eq(&self, other: &Self) -> bool {
        self.semantic_fingerprint == other.semantic_fingerprint
    }
}

impl PreparedLut3D {
    /// Prepare one parsed LUT for shared frame execution.
    pub fn new(lut: Lut3D) -> Self {
        let semantic_fingerprint = lut_semantic_fingerprint(&lut);
        Self { lut: Arc::new(lut), semantic_fingerprint }
    }

    /// Borrow the parsed immutable LUT payload.
    pub fn lut(&self) -> &Lut3D {
        &self.lut
    }

    /// Stable digest of the complete parsed LUT semantics.
    pub const fn semantic_fingerprint(&self) -> &[u8; 32] {
        &self.semantic_fingerprint
    }

    /// Conservative logical bytes retained by this prepared payload.
    ///
    /// This includes the complete allocated cube table and name storage plus
    /// fixed Rust values. It is a scheduling/cache charge, not allocator or
    /// process-resident-memory evidence.
    pub fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of::<Lut3D>())
            .saturating_add(self.lut.name.capacity())
            .saturating_add(
                self.lut.data.capacity().saturating_mul(std::mem::size_of::<[f32; 3]>()),
            )
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
    }
}

impl From<Lut3D> for PreparedLut3D {
    fn from(lut: Lut3D) -> Self {
        Self::new(lut)
    }
}

impl Serialize for PreparedLut3D {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.lut.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PreparedLut3D {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Lut3D::deserialize(deserializer).map(Self::new)
    }
}

impl std::ops::Deref for PreparedLut3D {
    type Target = Lut3D;

    fn deref(&self) -> &Self::Target {
        self.lut()
    }
}

fn lut_semantic_fingerprint(lut: &Lut3D) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.prepared-lut-3d.v1");
    hasher.update((lut.name.len() as u64).to_le_bytes());
    hasher.update(lut.name.as_bytes());
    hasher.update(lut.size.to_le_bytes());
    for value in lut.domain_min.into_iter().chain(lut.domain_max) {
        hasher.update(value.to_bits().to_le_bytes());
    }
    hasher.update((lut.data.len() as u64).to_le_bytes());
    for rgb in &lut.data {
        for value in rgb {
            hasher.update(value.to_bits().to_le_bytes());
        }
    }
    hasher.finalize().into()
}

#[derive(Clone)]
pub enum EffectRenderOp {
    ColorAdjust {
        exposure: f32,
        contrast: f32,
        saturation: f32,
        working_color_space: WorkingColorSpace,
    },
    /// Validated additive Basic Correction v2 exposure grade (scene-linear).
    ExposureGrade {
        grade: crate::ExposureGrade,
    },
    /// Working-space-aware Bradford white-balance adaptation.
    WhiteBalance {
        grade: crate::WhiteBalanceGrade,
    },
    /// COL-21 workbook White Balance: absolute Kelvin/tint, sample and strength.
    WhiteBalanceWorkbook {
        grade: crate::WhiteBalanceWorkbookGrade,
    },
    /// Lift/Gamma/Gain/Offset primary correction.
    Primaries {
        grade: crate::PrimariesGrade,
    },
    /// Three-way grading for the 35- and 50-key dialects of `builtin.color_wheel`.
    /// Both backends use the same canonical controls and working-space weights.
    /// Four-key projects retain the separate Primaries operation.
    ThreeWayColor {
        grade: crate::ThreeWayColorGrade,
    },
    /// Sampled six-zone scene-linear HDR correction.
    HdrGrading {
        grade: Arc<crate::PreparedHdrGrading>,
    },
    /// ASC CDL v1.2 no-clamp SOP/Saturation correction.
    AscCdl {
        grade: crate::AscCdlGrade,
    },
    /// ACES 1.3 Reference Gamut Compression in the Sequence working space.
    GamutCompression {
        grade: crate::GamutCompressionGrade,
    },
    /// CMT-08 Gamut Limiter v2 additive dialect for `builtin.gamut_compression`:
    /// a validated Float32 grade with scalar and dedicated device execution.
    ///
    /// The legacy `GamutCompression { grade }` op above keeps its hash tag 16,
    /// shape tag 17, old kernel and old pixels. This op takes hash/shape tag
    /// 196. Its three effective menu selections are exactly the validated
    /// grade; the legacy `amount` is inert and never part of the payload.
    GamutLimiter {
        /// Validated resolved menus: current gamut/gamma and limiting gamut.
        grade: crate::GamutLimiterGrade,
    },
    /// Scene-linear clipped-channel chroma reconstruction.
    HighlightRecovery {
        grade: crate::HighlightRecoveryGrade,
    },
    /// COL-14 Stage-A Shadow/Highlight additive v2 on
    /// `builtin.highlight_recovery`: a validated clean-room Float32 grade.
    ///
    /// The legacy `HighlightRecovery` op above keeps hash tag 17, shape tag 18,
    /// its cost/CPU+GPU admission and its pixels. This op takes hash/shape tag
    /// 198. Its twelve effective controls plus the
    /// working-space luma coefficients are exactly the validated grade; the
    /// legacy `threshold`/`rolloff`/`strength` are inert.
    ShadowHighlight {
        /// Validated Stage-A parameters compiled for one working colour space.
        grade: crate::ShadowHighlightGrade,
    },
    /// COL-14 Stage-B Shadow/Highlight: bounded temporal auto-amount smoothing
    /// plus scene detection over an exact current/past/future sample window.
    ///
    /// CPU and GPU Float32, FullFrame, deterministic. Hash/shape tag 200.
    /// `grade` carries the fourteen validated workbook
    /// controls (the full bag is seventeen descriptors including the three
    /// inert legacy rows); `plan` is the resolved COL-18 bounded symmetric
    /// window. The temporal-off Stage-A bag keeps the separate `ShadowHighlight`
    /// op (tag 198).
    ShadowHighlightTemporal {
        /// All fourteen workbook controls resolved at the output instant.
        grade: crate::ShadowHighlightGrade,
        /// Exact resolved sample shifts including the current-frame zero.
        plan: crate::AutoCorrectTemporalPlan,
    },
    /// Compresses straight Float32 pixels toward an authored color in HSL.
    ColorCompressor {
        /// Validated six-control grade with its precomputed target HSL.
        grade: crate::ColorCompressorGrade,
    },
    /// Working-space tone and gamut mapping with optional OOTF.
    /// Both Float32 backends use the same validated pixel-local grade.
    GamutMapping {
        /// Validated fourteen-control grade compiled for one working space.
        grade: crate::GamutMappingGrade,
    },
    /// Compiled RGB/YRGB and secondary color curves.
    ColorCurves {
        curves: Arc<crate::PreparedColorCurves>,
    },
    /// Unclamped scene-linear RGB hue, saturation, and lightness adjustment.
    HueSaturationLightness {
        grade: crate::HslGrade,
    },
    /// Scene-linear working RGB to refined AlphaMask qualification.
    Qualifier {
        qualifier: Arc<crate::PreparedQualifier>,
    },
    /// KEY-14 Stage-A/B HSL Keyer additive v2 dialect for `builtin.qualifier`:
    /// a validated CPU/GPU Float32 keyer, full-frame only.
    ///
    /// The legacy `Qualifier { qualifier }` op above keeps hash tag 14, shape
    /// tag 15, its old kernel, old pixels and the old GPU lane. This op takes
    /// hash/shape tag 202, cost 8 and one RGBA-f32 scratch
    /// frame. Its 41 fresh controls (39 stored by the frozen Stage-A bag), the
    /// two Stage-B filter blends and working-space luminance coefficients are
    /// exactly the validated keyer.
    QualifierKeyer {
        keyer: Arc<crate::PreparedQualifierKeyer>,
    },
    /// Scene-linear RGB chromaticity selection into an AlphaMask.
    ChromaKey {
        keyer: crate::PreparedChromaKey,
    },
    /// Six-control workbook Chroma Key matte (legacy `ChromaKey` stays apart).
    ChromaKeyWorkbook {
        keyer: crate::PreparedChromaKeyWorkbook,
    },
    /// Workbook Luma Key binary predicate and Euclidean edge thinning matte.
    LumaKeyMatte {
        prepared: crate::LumaKeyMattePrepared,
    },
    /// AlphaMask to opaque black/white working-RGB observation transform.
    MattePreview {
        invert: bool,
    },
    GaussianBlur {
        radius: f32,
    },
    /// Builtin Gaussian blur with explicit direction and edge-repeat weight.
    GaussianBlurControlled {
        grade: crate::GaussianBlurGrade,
    },
    /// Fixed-radius sharpening. The operation carries linear gain in 0..=40.
    Sharpen {
        amount: f32,
    },
    Vignette {
        intensity: f32,
        feather: f32,
    },
    /// Builtin Vignette controlled dialect (FLM-04), CPU Float32 only.
    ///
    /// This is additive: the legacy `Vignette` op above keeps its old CPU/GPU
    /// kernels and hash. A controlled op is selected structurally by the
    /// presence of at least one of the five FLM-04 properties on the node.
    VignetteControlled {
        grade: crate::VignettePrepared,
    },
    ChromaticAberration {
        amount: f32,
    },
    /// Prism Blur v2 additive dialect for `builtin.chromatic_aberration`
    /// (STY-17) uses full-frame Float32 processing on either backend.
    ///
    /// The legacy `ChromaticAberration { amount }` op above keeps its hash tag
    /// 4, shape tag 5, old kernel and old pixels. This op takes hash/shape tag
    /// 195. Its seven effective numeric controls are exactly the validated
    /// grade; the legacy `amount` is inert and never part of the payload.
    PrismBlur {
        /// Validated canonical grade: `position` plus five optical scalars.
        grade: crate::PrismBlurGrade,
    },
    Grain {
        amount: f32,
    },
    /// FLM-01 Film Grain Stage A additive dialect for `builtin.grain`: a
    /// validated Float32 lattice grain grade with a dedicated device pass.
    ///
    /// The legacy `Grain { amount }` op above keeps its hash tag 5, shape tag
    /// 6, point kind 4, raw/CPU/GPU paths and pixels. This op takes hash/shape
    /// tag 197. Its 22 effective controls plus the compiled frame state are
    /// exactly the validated grade; the legacy `amount`/`size` are inert.
    FilmGrain {
        /// Validated Stage-A parameters compiled for one frame coordinate.
        grade: crate::FilmGrainGrade,
    },
    /// Channel-scope invert evaluated on scene-linear RGB(A).
    ///
    /// `blend_with_original` is the retained fraction of the input pixel in
    /// `[0, 1]`: `0.0` keeps the inverted result and `1.0` is the identity. The
    /// graph builder never emits this operation for the identity, and pixels
    /// without positive coverage are left untouched by every scope.
    Invert {
        channels: crate::InvertChannels,
        blend_with_original: f32,
    },
    /// Separable box blur repeated over the selected axes.
    ///
    /// One pass is a normalized box average over `radius` pixels; repeating it
    /// `iterations` times approximates a Gaussian kernel with a triangular
    /// response. `radius` is the authored pixel radius, so the read extent is
    /// `ceil(radius) * iterations` and the graph declares that halo. Samples the
    /// kernel reaches beyond the frame either repeat the boundary pixel or count
    /// as transparent coverage, matching `repeat_edge_pixels`.
    BoxBlur {
        radius: f32,
        iterations: u32,
        direction: crate::BoxBlurDirection,
        repeat_edge_pixels: bool,
    },
    /// Unsharp mask: amplifies the difference against a Gaussian-blurred copy.
    ///
    /// `gain` is the dimensionless amount (`amount_percent / 100`, so `0` is
    /// identity and `5` is the authored maximum of 500%). `radius` is the
    /// Gaussian radius in pixels and `threshold` is the difference dead-zone in
    /// the effect working domain: per-channel differences whose magnitude is at
    /// or below it are left alone. Colors are not clamped, so HDR values keep
    /// their range.
    UnsharpMask {
        gain: f32,
        radius: f32,
        threshold: f32,
    },
    /// Hue, saturation, and lightness adjustment scoped to one authored hue band.
    ///
    /// The grade carries the band selection, the hue turn, chroma scale, and
    /// lightness offset, plus the optional colorize stage. It is evaluated on
    /// unclamped working-space RGB, so extended-range and negative channels keep
    /// their meaning and neutral pixels only receive the lightness offset.
    HueSaturation {
        grade: crate::HueSaturationGrade,
    },
    /// Hue-keyed black and white conversion.
    ///
    /// Six per-hue weights scale the working-space lightness of every pixel, and
    /// the authored tint then ramps the gray toward the tint color. The weighting
    /// is linear in lightness, so extended-range and negative channels keep their
    /// (unclamped) value, and pixels without a hue keep their own lightness.
    BlackAndWhite {
        grade: crate::BlackAndWhiteGrade,
    },
    /// Channel rewiring driven by ten per-pixel scalars (CHN-07).
    ///
    /// Each output channel copies one scalar sampled from the incoming pixel:
    /// a color channel, alpha, the working-space CIE Y, an HSL component, or
    /// the pixel's maximum/minimum. Values are copied without clamping, and
    /// neutral pixels report hue 0 and saturation 0 because neither is defined
    /// once chroma vanishes.
    ShiftChannels {
        grade: crate::ShiftChannelsGrade,
    },
    /// Directional (motion) blur: averages the frame along `direction_degrees` over a
    /// `length` pixel long smear. Angles rotate clockwise in screen coordinates, so 0
    /// smears to the right and 90 downwards. Colour is filtered with its coverage and
    /// values are never clamped.
    DirectionalBlur {
        length: f32,
        direction_degrees: f32,
    },
    /// Linear channel mixer: every output channel is a weighted sum of the three input
    /// channels plus a constant, authored in percent. Mixing is linear, so it runs in the
    /// scene-linear working domain without clamping.
    ChannelMixer {
        grade: crate::ChannelMixerGrade,
    },
    /// Drop shadow: the source coverage is offset, softened and tinted, then
    /// composited underneath (or instead of) the source. The shadow reads complete
    /// coverage from outside the frame as transparent, and the grade carries the
    /// final scene-linear shadow color.
    FindEdges {
        grade: crate::FindEdgesGrade,
    },
    /// Posterize: quantise each channel into the authored number of levels.
    Posterize {
        grade: crate::PosterizeGrade,
    },
    /// Mosaic: one colour per block of the authored pixel grid.
    Mosaic {
        grade: crate::MosaicGrade,
    },
    /// Motion tile: repeats the frame over a tiled, optionally mirrored field.
    MotionTile {
        grade: crate::MotionTileGrade,
    },
    /// Kaleidoscope: folds the frame into radial mirror wedges.
    Kaleidoscope {
        grade: crate::KaleidoscopeGrade,
    },
    /// Bevel: shades the coverage edge into a lit relief.
    Bevel {
        grade: crate::BevelGrade,
    },
    /// Scatter: replicates the frame with position-hashed jitter.
    Scatter {
        grade: crate::ScatterGrade,
    },
    /// Brush strokes: averages a short line of samples running along the
    /// authored stroke direction, with position-hashed phase and jitter.
    BrushStrokes {
        grade: crate::BrushStrokesGrade,
    },
    /// Threshold: black or white depending on the working-space luminance.
    Threshold {
        grade: crate::ThresholdGrade,
    },
    /// Tint: duotone remap of the working-space luminance between two authored
    /// targets.
    Tint {
        grade: crate::TintGrade,
    },
    /// Vibrance: a saturation scale that protects already saturated colours.
    Vibrance {
        grade: crate::VibranceGrade,
    },
    /// Tritone: a three-colour ramp sampled by the pixel's luminance.
    Tritone {
        grade: crate::TritoneGrade,
    },
    /// RadialBlur: a radial smear around an authored centre, either spinning
    /// (constant radius) or zooming (constant angle).
    RadialBlur {
        grade: crate::RadialBlurGrade,
    },
    /// Mirror: reflects the half plane opposite the authored axis, producing a
    /// picture that is symmetric about that axis.
    Mirror {
        grade: crate::MirrorGrade,
    },
    /// Convolution: a general 3x3 linear filter authored as nine cells.
    Convolution {
        grade: crate::ConvolutionGrade,
    },
    /// Polar coordinates: reinterprets the frame as an angle-radius pair or the
    /// inverse, sampling the source with the authored interpolation.
    PolarCoordinates {
        grade: crate::PolarCoordinatesGrade,
    },
    /// Flip: mirrors the frame about an authored axis through the centre.
    Flip {
        grade: crate::FlipGrade,
    },
    /// Ripple: pushes the frame in and out along the radius from a centre.
    Ripple {
        grade: crate::RippleGrade,
    },
    /// Wave warp: bends the frame along one travelling regular wave.
    WaveWarp {
        grade: crate::WaveWarpGrade,
    },
    /// Transform: moves, scales, skews and rotates the frame about its centre.
    Transform {
        grade: crate::TransformGrade,
    },
    /// Stabilization: inverse-sample a frozen camera correction on the actual frame.
    StabilizationWarp {
        /// Normalized source correction and inverse zoom.
        warp: crate::stabilization::StabilizationWarp,
    },
    /// Corner pin: pins the frame onto an arbitrary quadrilateral.
    CornerPin {
        grade: crate::CornerPinGrade,
    },
    /// Turbulent displace: warps the frame with a fractal value-noise field.
    TurbulentDisplace {
        grade: crate::TurbulentDisplaceGrade,
    },
    /// Deband: smooths the eight-bit colour banding of gradients.
    Deband {
        grade: crate::DebandGrade,
    },
    /// Ramp: paints a two-colour linear or radial gradient over the frame.
    Ramp {
        grade: crate::RampGrade,
    },
    /// Glow: blooms the bright parts of the frame with a blurred mask.
    Glow {
        grade: crate::GlowGrade,
    },
    /// Fractal noise: fills the frame with a fractal value-noise field.
    FractalNoise {
        grade: crate::FractalNoiseGrade,
    },
    /// Keylight: pulls a matte from a screen colour and despills the spill.
    Keylight {
        grade: crate::KeylightGrade,
    },
    /// Matte refine: softens, shifts, feathers, and cleans the carried matte.
    MatteRefine {
        grade: crate::MatteRefineGrade,
    },
    /// Arithmetic: combines the RGB channels with a constant per channel.
    Arithmetic {
        grade: crate::ArithmeticGrade,
    },
    /// Leave color: keeps one authored colour and decolours everything else.
    LeaveColor {
        grade: crate::LeaveColorGrade,
    },
    /// Change to colour: moves one authored colour family towards another.
    ChangeToColor {
        grade: crate::ChangeToColorGrade,
    },
    /// Broadcast safe: pulls the signal back inside the authored IRE amplitude.
    BroadcastSafe {
        grade: crate::BroadcastSafeGrade,
    },
    /// HDR tone mapping: compresses scene-linear values onto the display range.
    HdrToneMapping {
        grade: crate::HdrToneMappingGrade,
    },
    /// Choker: erodes or dilates the frame alpha and leaves the colour untouched.
    Choker {
        grade: crate::ChokerGrade,
    },
    /// Test signals: generates a calibration frame from the pixel position alone.
    TestSignals {
        grade: crate::TestSignalsGrade,
    },
    /// Four-color gradient: blends four authored colours by inverse distance.
    FourColorGradient {
        grade: crate::FourColorGradientGrade,
    },
    /// Color balance: shifts the shadow, midtone, and highlight colours apart.
    ColorBalance {
        grade: crate::ColorBalanceGrade,
    },
    /// Minimax: minimum or maximum morphology over the selected channels.
    Minimax {
        grade: crate::MinimaxGrade,
    },
    /// Spill suppressor: neutralises the backdrop colour that bounced onto the subject.
    SpillSuppressor {
        grade: crate::SpillSuppressorGrade,
    },
    /// Lens distortion: removes (or adds) the projection of a camera lens.
    LensDistortion {
        grade: crate::LensDistortionGrade,
    },
    /// Lens flare: adds the flare of a camera lens over the source frame.
    LensFlare {
        grade: crate::LensFlareGrade,
    },
    /// Bulge: magnifies an elliptical region of the frame.
    Bulge {
        grade: crate::BulgeGrade,
    },
    /// Split: slides the two halves of the frame apart along an authored line.
    Split {
        grade: crate::SplitGrade,
    },
    /// Linear colour key: keys a colour out with a tolerance and softness ramp.
    LinearColorKey {
        grade: crate::LinearColorKeyGrade,
    },
    /// Extract: turns an authored channel into a matte using a black point,
    /// a white point and a softness around each of them.
    Extract {
        grade: crate::ExtractGrade,
    },
    /// ColourOffset: shifts the red, green and blue channels along the row by
    /// their own authored phase, resolving outside samples with an overflow mode.
    ColorOffset {
        grade: crate::ColorOffsetGrade,
    },
    /// Brightness and contrast: one gain and one offset in the working domain,
    /// clamped into the display domain by the legacy toggle.
    BrightnessContrast {
        grade: crate::BrightnessContrastGrade,
    },
    /// Levels: per-channel input and output points around a gamma, with one
    /// clipping mode for each end of the output range.
    Levels {
        grade: crate::LevelsGrade,
    },
    /// Offset: translates the frame by an authored shift and wraps the pixels
    /// that leave one edge back onto the opposite edge.
    Offset {
        grade: crate::OffsetGrade,
    },
    /// Twirl: rotates the frame around a centre with a quadratic falloff that
    /// reaches zero at the authored radius.
    Twirl {
        grade: crate::TwirlGrade,
    },
    /// Spherize distortion: bulges a circular region into a sphere (DST-05).
    Spherize {
        grade: crate::SpherizeGrade,
    },
    /// Magnify: enlarges a lens-shaped region around a centre (DST-07).
    Magnify {
        grade: crate::MagnifyGrade,
    },
    /// Dent: pulls pixels towards (or pushes them away from) a circular
    /// control point (DST-16).
    Dent {
        grade: crate::DentGrade,
    },
    /// Warp: bends the layer along an arc and optionally distorts it across
    /// and along that arc (DST-14).
    Warp {
        grade: crate::WarpGrade,
    },
    /// Grid warp: displaces a checkerboard of cell corners along the cell
    /// diagonals (DST-09).
    GridWarp {
        grade: crate::GridWarpGrade,
    },
    /// Bezier warp: remaps the layer through an authored Coons patch whose four
    /// edges are cubic Bezier curves (DST-15).
    BezierWarp {
        grade: crate::BezierWarpGrade,
    },
    /// Reproject a complete stereo frame onto a centered output grid.
    VrConverter {
        grade: crate::VrConverterGrade,
    },
    /// VR rotate sphere: re-projects the layer through a virtual-reality
    /// equirectangular sphere rotated by the authored tilt, pan and roll.
    VrRotateSphere {
        grade: crate::VrRotateSphereGrade,
    },
    /// VR sphere to plane: projects an equirectangular frame through a virtual
    /// camera with an authored horizontal field of view and projection tilt.
    VrSphereToPlane {
        grade: crate::VrSphereToPlaneGrade,
    },
    /// VR project 2D: projects a flat card onto an equirectangular frame at an
    /// authored angular scale, with separate source and projection poses.
    VrProject2D {
        grade: crate::VrProject2DGrade,
    },
    /// Wire removal: clones pixels from a parallel displacement across an
    /// authored line (RES-07).
    WireRemoval {
        grade: crate::WireRemovalGrade,
    },
    /// Film-style grain keyed off the integer pixel position (FLM-02).
    Noise {
        grade: crate::NoiseGrade,
    },
    /// ColorEmboss: per-channel relief computed from the Sobel gradient of
    /// the working-space colour.
    ColorEmboss {
        grade: crate::ColorEmbossGrade,
    },
    /// Emboss: directional relief computed from the Sobel gradient of the
    /// scene-linear luminance, blended over the source. The gradient reads the
    /// unmodified frame, so repeated passes are order independent.
    Emboss {
        grade: crate::EmbossGrade,
    },
    DropShadow {
        grade: crate::DropShadowGrade,
    },
    /// Source-relative hard crop expressed as normalized edge insets.
    ///
    /// Pixels outside the remaining rectangle become transparent black before
    /// the Clip spatial transform. Insets are evaluated in the complete source
    /// frame coordinate system, including tiled/ROI execution.
    Crop {
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    },
    /// Builtin Crop with at least one of the 缩放 zoom or 羽化边缘 edge
    /// feather controls changing the result.
    ///
    /// CPU Float32 only. Zoom maps the kept rectangle back across the full
    /// output frame with premultiplied bilinear sampling; feather is an inward
    /// straight-alpha ramp of `0..=100` output pixels applied after the crop.
    CropControlled {
        grade: crate::CropGrade,
    },
    /// Deterministic finite temporal-sample proof processor.
    ///
    /// The output coverage-correctly mixes the current upstream frame and the
    /// source frame at `time + sample_offset`: straight-alpha inputs are
    /// premultiplied for interpolation, then returned as straight alpha. At the
    /// effect-domain zero crossing the signed time remains exact; source-handle
    /// policy belongs to the prepared placement Adapter. A temporal executor
    /// must provide both frames; single-frame executors fail admission before
    /// reaching this operation.
    TemporalFrameBlend {
        /// Exact signed sample offset in the Clip visual author domain.
        /// Negative values request history and positive values request
        /// lookahead.
        sample_offset: TimelineTime,
        /// Weight of the offset sample in `[0, 1]`.
        mix: f32,
    },
    /// Hold an exact retimed stage input or mix two of its exact instants.
    TemporalFrameResample {
        /// First sample relative to this output in the owner's visual time domain.
        first: TimelineTime,
        /// Second sample when the output lies between two source frames.
        following: Option<TimelineTime>,
        /// Straight-coverage interpolation weight of the following sample.
        weight: f32,
    },
    /// Motion-gated grain reduction over the entering value's two neighbors.
    TemporalGrain {
        /// Bound offsets and shared RGB calibration.
        grade: crate::grain_temporal::GrainTemporalGrade,
    },
    /// Finite shutter over distinct, stage-entering frame samples.
    MotionBlur {
        /// Exposure phases, exact owner-relative samples and luma weights.
        grade: Arc<crate::motion_blur::MotionBlurGrade>,
    },
    /// Invert a local blur kernel using registered, sharper neighbors.
    MotionDeblur {
        /// The analyzed frame shifts, PSF method and reconstruction controls.
        grade: Arc<crate::motion_deblur::MotionDeblurGrade>,
    },
    /// First-frame colour stabilisation driven by current and reference samples.
    ///
    /// Both Float32 backends require the stage-entering value at the
    /// exact offset frozen in the grade. Single-frame execution is invalid.
    Deflicker {
        /// Frozen sampling controls, temporal anchor and luminance coefficients.
        grade: crate::DeflickerGrade,
    },
    /// Clean-room Simple Wire Removal: Fade, Frame Offset, Displace or
    /// Displace Horizontal in CPU Float32.
    ///
    /// `frame_shift` is `Some` exactly for the Frame Offset style. `Some(0)`
    /// still forces a temporal node; spatial styles keep it `None` and run on
    /// the ordinary single-frame path. No GPU lowering exists for this op.
    SimpleWireRemoval {
        /// Validated authored controls, including inert controls for the style.
        grade: crate::SimpleWireRemovalGrade,
        /// Exact offset from the output time to the sampled entering frame, or
        /// `None` for the three single-frame spatial styles.
        frame_shift: Option<TimelineTime>,
    },
    /// Spatial noise-band attenuation driven by a frozen RGB calibration.
    SpatialGrain {
        /// Bound spatial kernel coefficients.
        grade: crate::grain_spatial::GrainSpatialGrade,
    },
    /// Channel blur: blurs the red, green, blue and alpha channels independently.
    ChannelBlur {
        /// Authored per-channel amounts, edge behaviour, and direction.
        grade: crate::ChannelBlurGrade,
    },
    /// Median: replaces every pixel with the per-channel median of its window.
    Median {
        /// Authored window radius and the alpha toggle.
        grade: crate::MedianGrade,
    },
    /// Selective colour: moves CMYK ink inside nine hue and tone ranges.
    SelectiveColor {
        /// Authored method, colour range, trim amounts and nine ink rows.
        grade: crate::SelectiveColorGrade,
    },
    /// Roughen edges: grows shape edges out along a fractal field.
    RoughenEdges {
        /// Authored edge type, displacement, field shape and colouring.
        grade: crate::RoughenEdgesGrade,
    },
    /// Eyedropper fill: floods the layer with a statistic of one sample window.
    EyedropperFill {
        /// Authored sample point, radius, statistic and mix amount.
        grade: crate::EyedropperFillGrade,
    },
    /// Checkerboard: paints a pixel-local checker grid with feathered edges.
    Checkerboard {
        /// Authored anchor, cell sizing, feathering, colour and blend mode.
        grade: crate::CheckerboardGrade,
    },
    /// Cell pattern: paints a pixel-local Worley cell field.
    CellPattern {
        /// Authored cell type, field shaping, evolution and tiling.
        grade: crate::CellPatternGrade,
    },
    /// Fractal: paints an escape-time set with oversampling and a palette.
    Fractal {
        /// Authored set mode, equation, viewport, palette and quality.
        grade: crate::FractalGrade,
    },
    /// Grid: paints pixel-local grid lines with feathered edges.
    Grid {
        /// Authored anchor, cell sizing, border, feathering, colour and blend
        /// mode.
        grade: crate::GridGrade,
    },
    /// Circle and ellipse: paints a pixel-local soft-edged circle.
    CircleEllipse {
        /// Authored centre, radius, edge, feathering, colour and blend mode.
        grade: crate::CircleEllipseGrade,
    },
    /// Circle and ellipse v2: homothetic ellipse field with five Edge modes.
    CircleEllipseV2 {
        /// Authored centre, two semi-axes, Edge mode, active Contextual Slider,
        /// feathering, colour and blend mode.
        grade: crate::CircleEllipseV2Grade,
    },
    /// Stroke: paints a closed band along the layer's alpha contour.
    Stroke {
        /// Authored ink, band width, profile, opacity and paint style.
        grade: crate::StrokeGrade,
    },
    /// Particle System: paints the immutable live set from the exact author-time query.
    ParticleSystem {
        /// Birth-ordered particles in normalized and physical coordinates.
        particles: Arc<[crate::particle_system::Particle]>,
        /// Compositing mode at the requested author time.
        blend: crate::particle_system::ParticleBlend,
    },
    /// Mask path stroke: paints a brush stroke along time-resolved clip paths.
    MaskPathStroke {
        /// Ordered immutable geometry and brush controls, independent of clip IDs.
        geometry: Arc<crate::MaskPathStrokeGeometry>,
    },
    /// Phased dashed strokes along image contours or native mask paths.
    Vegas {
        /// Validated authored controls (all 26 fields, including mode-inactive ones).
        grade: crate::VegasGrade,
        /// Enabled clip mask shapes in author order for mask-path strokes.
        /// Empty for image-contour strokes.
        masks: Arc<[crate::mask::MaskShape]>,
    },
    /// Fill: paints the whole layer with one colour behind an inset feather ramp.
    Fill {
        /// Authored feather, colour, invert and opacity.
        grade: crate::FillGrade,
    },
    /// Dust and scratches: replaces a pixel with its window median when the
    /// centre deviates from that median by more than the threshold.
    DustScratches {
        /// Authored window radius, repair threshold and the alpha toggle.
        grade: crate::DustScratchesGrade,
    },
    /// Key cleaner: erodes, softens and re-steepens the alpha edge of a keyed
    /// matte without touching the colour channels.
    KeyCleaner {
        /// Authored edge radius, chatter fraction, alpha contrast and strength.
        grade: crate::KeyCleanerGrade,
    },
    /// Remove color matting: recovers a straight-alpha sample from the matte
    /// background it was composited over.
    RemoveColorMatting {
        /// Authored matte background and the clip switch.
        grade: crate::RemoveColorMattingGrade,
    },
    /// Photo filter: tints the frame with a photographic gel.
    PhotoFilter {
        /// Authored gel colour, density and the preserve-luminosity switch.
        grade: crate::PhotoFilterGrade,
    },
    /// JPEG damage: block quantisation, seam darkening and mosaic noise.
    JpegDamage {
        /// Authored quality, grid, residual scale and scaling component.
        grade: crate::JpegDamageGrade,
    },
    /// Colour map: maps a phase derived from the pixel onto a cyclic palette.
    Colorama {
        /// Authored phase, palette, write-back, match and matte controls.
        grade: crate::ColoramaGrade,
    },
    /// Channel combiner: rewrites the RGBA slots from a source template.
    ChannelCombiner {
        /// Authored template, inversion, solid alpha and colour-space weights.
        grade: crate::ChannelCombinerGrade,
    },
    /// Coverage-weighted bilateral filtering.
    BilateralBlur {
        /// Validated grid controls.
        grade: crate::BilateralBlurGrade,
    },
    /// Smart blur: a separable range-domain mean gated by luminance distance.
    SmartBlur {
        /// Authored radius, luminance threshold and output mode.
        grade: crate::SmartBlurGrade,
    },
    /// Deinterlace: rebuilds the odd rows from their retained even-row
    /// neighbours with a symmetric vertical tap window.
    Deinterlace {
        /// Authored softness, which widens the vertical tap window.
        grade: crate::DeinterlaceGrade,
    },
    /// Watercolor: a guide-gated diffusion over a square window.
    Watercolor {
        /// Authored guide channel and smoothness.
        grade: crate::WatercolorGrade,
    },
    /// Scanlines: a coordinate-driven CRT band pattern with per-channel
    /// phase offsets and a selectable composite operator.
    Scanlines {
        /// Authored band geometry, colours and composite controls.
        grade: crate::ScanlinesGrade,
    },
    /// Abstraction: a quantised redraw of a pre-blurred frame with an
    /// optional edge overlay.
    Abstraction {
        /// Authored blur, quantisation and edge controls.
        grade: crate::AbstractionGrade,
    },
    /// Cartoon: posterises the frame into flat shades and optionally traces
    /// the shade boundaries with an ink edge overlay.
    Cartoon {
        /// Authored shade detail, edge ink and render mode controls.
        grade: crate::CartoonGrade,
    },
    /// Light leak: a tinted streak that brightens the frame along an authored
    /// direction, with an optional per-frame flicker.
    LightLeak {
        /// Authored leak intensity, tint, geometry and blend.
        grade: crate::LightLeakGrade,
    },
    /// Highlight: streaks the frame's bright pixels along an authored
    /// direction, optionally merging the streak back under the source.
    Highlight {
        /// Authored threshold, streak geometry and merge controls.
        grade: crate::HighlightGrade,
    },
    /// Color difference key: builds a matte from the colour distance between
    /// each pixel and an authored key colour.
    ColorDifferenceKey {
        /// Authored key colour, accuracy, partial mattes and mask levels.
        grade: crate::ColorDifferenceKeyGrade,
    },
    /// Cineon converter: decodes or encodes the frame between 10-bit Cineon
    /// log code values and the authored internal range.
    CineonConverter {
        /// Authored direction, points, gamma and highlight roll-off.
        grade: crate::CineonConverterGrade,
    },
    /// Chromatic adaptation: re-expresses the frame under another illuminant
    /// white point through a cone response transform.
    ChromaticAdaptation {
        /// Authored transform, the two white points and the transfer function.
        grade: crate::ChromaticAdaptationGrade,
    },
    /// Star burst: lays a procedural star field over the frame.
    StarBurst {
        /// Authored lattice, star shape and blend.
        grade: crate::StarBurstGrade,
    },
    /// Colour space transform: converts primaries and transfer functions.
    ColorSpaceTransform {
        /// Authored spaces, transfer functions and mapping settings.
        grade: crate::ColorSpaceTransformGrade,
    },
    /// Apply a frozen, named OCIO conversion and return to the working space.
    OcioColorSpaceTransform {
        /// Exact authored and working-space processor routes.
        route: Arc<crate::PreparedOcioColorSpaceTransform>,
    },
    ColorProfileConverter {
        lut: Arc<PreparedLut3D>,
        sqrt_input: bool,
    },
    /// ACES transform: applies the ACES RRT and an optional ODT.
    AcesTransform {
        /// Authored ACES version, transforms, exposure and tone controls.
        grade: crate::AcesTransformGrade,
    },
    /// Light sweep: sweeps an authored beam of light across the frame.
    LightSweep {
        /// Authored beam geometry, intensities, tint and reception mode.
        grade: crate::LightSweepGrade,
    },
    /// Beam: draws a soft line of light between two authored points.
    Beam {
        /// Authored endpoints, thickness, falloff, tint and highlight.
        grade: crate::BeamGrade,
    },
    /// Strobe: flashes the frame to a colour, or masks its layer, on a schedule.
    Strobe {
        /// Authored flash colour, schedule, mode and operator.
        grade: crate::StrobeGrade,
    },
    /// Radial shadow: projects the frame's coverage away from a point light
    /// onto a plane behind it, with optional softness and a glass-edge tint.
    RadialShadow {
        /// Authored light, projection distance, softness and render controls.
        grade: crate::RadialShadowGrade,
    },
    /// One built-in film stock's cast, contrast, grain, halation, and fade over
    /// three spatial passes.
    FilmLook {
        /// Authored film stock, strength, grain, halation, glow, tint, contrast and fade.
        grade: crate::FilmLookGrade,
    },
    /// Zoom blur: sweeps samples along rays radiating from a centre.
    ZoomBlur {
        /// Authored smoothing, zoom amount, blur type, centre and quality.
        grade: crate::ZoomBlurGrade,
    },
    /// Page turn: folds the frame around an authorable corner and shades the
    /// revealed back page.
    PageTurn {
        /// Authored controls, fold, light, render mode and paper colour.
        grade: crate::PageTurnGrade,
    },
    /// Difference matte: keys the frame against a separate reference picture.
    ///
    /// The premultiplied difference between the frame and the reference is
    /// averaged horizontally, then vertically, and pixels no further apart than
    /// the tolerance stay background.
    DifferenceMatte {
        /// Authored layer slot, size mode, tolerance, softness and blur.
        grade: crate::DifferenceMatteGrade,
    },
    /// Blend: composites the frame with a second layer delivered on another
    /// layer, using one of five documented modes and a mix with the original.
    Blend {
        /// Authored layer slot, mode, mix with the original and size mode.
        grade: crate::BlendGrade,
    },
    /// Extract channels and mix an optional second picture.
    Calculations {
        grade: crate::CalculationsGrade,
    },
    /// Assign independent channel values from the current or an auxiliary raster.
    SetChannels {
        grade: crate::SetChannelsGrade,
    },
    /// Combine a primary view and a right auxiliary view into an anaglyph or stereo layout.
    AnaglyphStereo {
        grade: crate::AnaglyphStereoGrade,
    },
    /// Compound arithmetic: runs one of the fifteen documented operators on the
    /// frame and a second layer delivered on another layer.
    CompoundArithmetic {
        /// Authored layer slot, operator, channels, overflow, stretch and mix.
        grade: crate::CompoundArithmeticGrade,
    },
    /// Compound blur: blurs the frame with a second layer delivered on another
    /// layer as the per-pixel radius map.
    CompoundBlur {
        /// Authored layer slot, maximum radius, size mode and invert flag.
        grade: crate::CompoundBlurGrade,
    },
    /// Texturize: lights the frame with a second layer delivered on another
    /// layer, used as the per-pixel height map.
    Texturize {
        /// Authored layer slot, light direction, contrast and placement.
        grade: crate::TexturizeGrade,
    },
    /// Picture in picture: composites a resampled, framed window of the frame
    /// over itself, with an optional border, fill and drop shadow.
    PictureInPicture {
        /// The thirty-five authored controls.
        grade: crate::PictureInPictureGrade,
    },
    /// Inner/outer key: keys the frame against a colour sampled at an authored
    /// point, keeping the pixels on one side of that screen colour.
    InnerOuterKey {
        /// The nine authored controls.
        grade: crate::InnerOuterKeyGrade,
    },
    /// Composite the input over a scene-linear solid.
    SolidComposite {
        grade: crate::SolidCompositeGrade,
    },
    /// Shape: draws a rectangle, circle, ellipse, polygon, star or line with
    /// fill and stroke, composited against the source.
    Shape {
        /// The fourteen authored geometry, colour and blending controls.
        grade: crate::ShapeGrade,
    },
    /// Write primary coverage from a matte channel.
    SetMatte {
        grade: crate::SetMatteGrade,
    },
    /// Resample the primary image using a separate graph-local or host map.
    DisplacementMap {
        grade: crate::DisplacementMapGrade,
    },
    /// Grow the source raster symmetrically with transparent padding.
    GrowBounds {
        /// Exact whole-pixel padding on each side.
        grade: crate::GrowBoundsGrade,
    },
    /// Remap a picture inside its resolved clip-local boundary mask.
    Smear {
        /// Source and boundary geometry evaluated at this graph's time.
        grade: Arc<crate::mask_deformation::MaskDeformation>,
    },
    /// Map a resolved source contour to a destination contour.
    Reshape {
        /// Contours and authored correspondence evaluated for this graph.
        grade: Arc<crate::mask_deformation::MaskDeformation>,
    },
    /// Enlarge the raster about its center with an edge-directed filter.
    DetailPreservingUpscale {
        /// Scale, noise reduction, detail and coverage controls.
        grade: crate::DetailPreservingUpscaleGrade,
    },
    /// Blur along a scalar map interpreted as heights or directions.
    VectorBlur {
        grade: crate::VectorBlurGrade,
    },
    /// Integrate light from an extracted, multiscale emitter on the current image.
    LightRays {
        grade: Arc<crate::LightRaysGrade>,
    },
    /// Integrate a shaped lens aperture with an optional focus-distance raster.
    CameraLensBlur {
        grade: Arc<crate::CameraLensBlurGrade>,
    },
    /// Elliptical blur outside a sharp band of an explicit depth map.
    DepthBlur {
        grade: crate::DepthBlurGrade,
    },
    /// Branching light over the current raster's Alpha obstacle field.
    AdvancedLightning {
        grade: Arc<crate::advanced_lightning::AdvancedLightningGrade>,
    },
    /// Sample an environment through the frozen scene camera.
    EnvironmentMap {
        grade: Arc<crate::environment_map::EnvironmentMapGrade>,
    },
    /// Project a layer onto an analytic surface with optional reflections.
    SurfaceMap {
        grade: Arc<crate::surface_map::SurfaceMapGrade>,
    },
    /// Analytic lights and material response, with optional Map input.
    LightingEffects {
        grade: Arc<crate::lighting_effects::LightingGrade>,
    },
    /// Apply a time-frozen set of native Paint strokes.
    Paint {
        grade: Arc<crate::paint::PaintFrame>,
    },
    /// Sample a frozen, ordered distortion field.
    Liquify {
        grade: Arc<crate::liquify::LiquifyFrame>,
    },
    /// Film softening and fixed-time optical and emulsion defects.
    FilmDamage {
        grade: Arc<crate::film_damage::FilmDamage>,
    },
    /// Integrate visibility in the depth camera's coordinate system.
    AmbientOcclusion {
        grade: crate::ambient_occlusion::AmbientOcclusionGrade,
    },
    /// Interpret a typed original-media plane as color, without color conversion.
    ChannelExtract {
        grade: crate::data_plane::ChannelExtractGrade,
    },
    /// Publish the complete picture selected by a stage-bound time map.
    TimeDisplacement {
        grade: crate::time_displacement::TimeDisplacementGrade,
    },
    /// Height field prepared on the author grid.
    WaveWorld {
        grade: Arc<crate::wave_world::WaveWorldGrade>,
    },
    /// Composite a color or an independent gradient through native depth.
    Fog3D {
        grade: crate::fog3d::Fog3DGrade,
    },
    /// Weighted ID selection. Keep the canonical request only on the graph.
    MultiIdMatte {
        grade: crate::data_plane::multi_id::MultiIdMatteGrade,
        selection: std::sync::Arc<crate::data_plane::multi_id::MultiIdList>,
    },
    /// Select coverage from a typed original-media plane.
    DataMatte {
        grade: crate::data_plane::DataMatteGrade,
    },
    /// Project separate near and far apertures from the original camera depth.
    FieldDepth {
        grade: crate::field_depth::FieldDepthGrade,
    },
    CleanPlate {
        grade: crate::clean_plate::CleanPlateGrade,
    },
    /// Fixes isolated source pixels and applies author-ordered patches.
    DeadPixelFixer {
        grade: Arc<crate::dead_pixel_fixer::DeadPixelGrade>,
    },
    /// Refract through a source-local or independent bump map.
    Glass {
        grade: crate::GlassGrade,
        /// Only bound for composition-light mode at the exact Sequence time.
        lighting: Option<Arc<crate::GlassSceneLighting>>,
        /// Physical projection bound at the actual raster owner.
        projection: Option<crate::GlassProjection>,
    },
    /// Refract the bottom and reflect the sky through a water height field.
    Caustics {
        grade: Arc<crate::CausticsGrade>,
    },
    /// Project a two-sided card grid driven by two independent gradient maps.
    CardDance {
        grade: Arc<crate::CardDanceGrade>,
    },
    /// Project the independently released faces of a fractured sheet.
    Shatter {
        grade: Arc<crate::ShatterGrade>,
    },
    /// Owner-time integrated bubble geometry with live picture inputs.
    Foam {
        grade: Arc<crate::FoamGrade>,
    },
    /// Reconstruct a frame from the measured inverse motion field.
    MotionWarp {
        grade: Arc<crate::MotionWarpGrade>,
    },
    /// Draw measured source-space trajectories at the current author time.
    PointTrails {
        grade: Arc<crate::PointTrailsGrade>,
    },
    /// Assemble a grid of independently sampled pictures.
    VideoCollage {
        grade: crate::VideoCollageGrade,
    },
    /// Counter-shift red and blue around the green reference channel.
    ChromaticAberrationRemoval {
        grade: crate::ChromaticAberrationRemovalGrade,
    },
    /// Project the layer as a rotated card under a perspective camera.
    Basic3D {
        grade: crate::Basic3DGrade,
    },
    /// View the layer from an orbital camera and fill rays that miss its rectangle.
    CameraView {
        grade: crate::CameraViewGrade,
    },
    /// Fill a cropped source rectangle's blanking within the original raster.
    BlankingFill {
        grade: crate::BlankingFillGrade,
    },
    /// Whole-frame tonal equalization over an 8-bit quantized histogram.
    Equalize {
        /// The histogram mode and post-equalization blend amount.
        grade: crate::EqualizeGrade,
    },
    /// Whole-frame automatic color and tonal correction.
    AutoCorrect {
        /// The six per-frame correction controls.
        grade: crate::AutoCorrectGrade,
    },
    /// Whole-frame automatic color and tonal correction over a bounded exact
    /// current/past/future sample window.
    AutoCorrectTemporal {
        /// The six correction controls resolved at the output instant.
        grade: crate::AutoCorrectGrade,
        /// Exact resolved sample shifts, including the current-frame zero.
        plan: crate::AutoCorrectTemporalPlan,
    },
    /// Whole-frame tolerance flood fill with connected masking and straight-alpha blending.
    PaintBucket {
        /// The ten per-frame fill controls.
        grade: crate::PaintBucketGrade,
    },
    /// Whole-frame stateless particle splatting of grid-cell tiles.
    PixelPolly {
        /// The nine per-frame controls plus effect-owner time and nominal rate.
        grade: crate::PixelPollyGrade,
    },
    /// Whole-frame reconstruction of a grid of shaded textured disks.
    BallAction {
        /// The twelve authored controls, stored as validated f64 values.
        grade: crate::BallActionGrade,
    },
    /// Whole-frame plasma generator with independent colour and coverage phases.
    Plasma {
        /// The twenty-four authored controls, stored as validated f64 values.
        grade: crate::PlasmaGrade,
    },
    Lut3D {
        lut: Arc<PreparedLut3D>,
        intensity: f32,
        /// Additive sampling, inversion, and input-domain semantics.
        options: crate::Lut3DOptions,
    },
    Custom {
        key: String,
        params: serde_json::Value,
        cache_key: Option<String>,
        cache_policy: EffectCachePolicy,
        /// Immutable implementation bound during Definition preparation.
        ///
        /// Definition/Builder evaluation is the only supported binding path.
        /// Raw graph utilities may leave this empty only to exercise rejection:
        /// compilation fails closed when a reachable Custom node is unbound.
        processor: Option<CustomEffectProcessorBinding>,
    },
    /// Integrated Float32 grading, secondary selection and vignette.
    /// The scalar and device kernels share the frozen 13/20/36-key grade.
    LumetriColor {
        /// Validated controls and working-space luminance.
        grade: crate::LumetriColorGrade,
    },
}

impl std::fmt::Debug for EffectRenderOp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ColorAdjust {
                exposure,
                contrast,
                saturation,
                working_color_space,
            } => formatter
                .debug_struct("ColorAdjust")
                .field("exposure", exposure)
                .field("contrast", contrast)
                .field("saturation", saturation)
                .field("working_color_space", working_color_space)
                .finish(),
            Self::ExposureGrade { grade } => {
                formatter.debug_struct("ExposureGrade").field("grade", grade).finish()
            }
            Self::WhiteBalance { grade } => {
                formatter.debug_struct("WhiteBalance").field("grade", grade).finish()
            }
            Self::WhiteBalanceWorkbook { grade } => formatter
                .debug_struct("WhiteBalanceWorkbook")
                .field("semantic_fingerprint", &grade.semantic_fingerprint())
                .finish(),
            Self::Primaries { grade } => {
                formatter.debug_struct("Primaries").field("grade", grade).finish()
            }
            Self::ThreeWayColor { grade } => {
                formatter.debug_struct("ThreeWayColor").field("grade", grade).finish()
            }
            Self::HdrGrading { grade } => formatter
                .debug_struct("HdrGrading")
                .field("semantic_fingerprint", grade.semantic_fingerprint())
                .finish(),
            Self::AscCdl { grade } => {
                formatter.debug_struct("AscCdl").field("grade", grade).finish()
            }
            Self::GamutCompression { grade } => {
                formatter.debug_struct("GamutCompression").field("grade", grade).finish()
            }
            Self::GamutLimiter { grade } => {
                formatter.debug_struct("GamutLimiter").field("grade", grade).finish()
            }
            Self::HighlightRecovery { grade } => {
                formatter.debug_struct("HighlightRecovery").field("grade", grade).finish()
            }
            Self::ShadowHighlight { grade } => {
                formatter.debug_struct("ShadowHighlight").field("grade", grade).finish()
            }
            Self::ShadowHighlightTemporal { grade, plan } => formatter
                .debug_struct("ShadowHighlightTemporal")
                .field("grade", grade)
                .field("plan", plan)
                .finish(),
            Self::ColorCompressor { grade } => {
                formatter.debug_struct("ColorCompressor").field("grade", grade).finish()
            }
            Self::GamutMapping { grade } => {
                formatter.debug_struct("GamutMapping").field("grade", grade).finish()
            }
            Self::LumetriColor { grade } => {
                formatter.debug_struct("LumetriColor").field("grade", grade).finish()
            }
            Self::ColorCurves { curves } => {
                formatter.debug_struct("ColorCurves").field("curves", curves).finish()
            }
            Self::HueSaturationLightness { grade } => {
                formatter.debug_struct("HueSaturationLightness").field("grade", grade).finish()
            }
            Self::Qualifier { qualifier } => formatter
                .debug_struct("Qualifier")
                .field("semantic_fingerprint", qualifier.semantic_fingerprint())
                .finish(),
            Self::QualifierKeyer { keyer } => formatter
                .debug_struct("QualifierKeyer")
                .field("semantic_fingerprint", keyer.semantic_fingerprint())
                .finish(),
            Self::ChromaKey { keyer } => {
                formatter.debug_struct("ChromaKey").field("keyer", keyer).finish()
            }
            Self::ChromaKeyWorkbook { keyer } => formatter
                .debug_struct("ChromaKeyWorkbook")
                .field("semantic_fingerprint", &keyer.semantic_fingerprint())
                .finish(),
            Self::LumaKeyMatte { prepared } => {
                formatter.debug_struct("LumaKeyMatte").field("prepared", prepared).finish()
            }
            Self::MattePreview { invert } => {
                formatter.debug_struct("MattePreview").field("invert", invert).finish()
            }
            Self::GaussianBlur { radius } => {
                formatter.debug_struct("GaussianBlur").field("radius", radius).finish()
            }
            Self::GaussianBlurControlled { grade } => {
                formatter.debug_struct("GaussianBlurControlled").field("grade", grade).finish()
            }
            Self::CropControlled { grade } => {
                formatter.debug_struct("CropControlled").field("grade", grade).finish()
            }
            Self::Sharpen { amount } => {
                formatter.debug_struct("Sharpen").field("amount", amount).finish()
            }
            Self::Vignette { intensity, feather } => formatter
                .debug_struct("Vignette")
                .field("intensity", intensity)
                .field("feather", feather)
                .finish(),
            Self::VignetteControlled { grade } => {
                formatter.debug_struct("VignetteControlled").field("grade", grade).finish()
            }
            Self::ChromaticAberration { amount } => {
                formatter.debug_struct("ChromaticAberration").field("amount", amount).finish()
            }
            Self::PrismBlur { grade } => {
                formatter.debug_struct("PrismBlur").field("grade", grade).finish()
            }
            Self::Grain { amount } => {
                formatter.debug_struct("Grain").field("amount", amount).finish()
            }
            Self::FilmGrain { grade } => {
                formatter.debug_struct("FilmGrain").field("grade", grade).finish()
            }
            Self::Invert { channels, blend_with_original } => formatter
                .debug_struct("Invert")
                .field("channels", channels)
                .field("blend_with_original", blend_with_original)
                .finish(),
            Self::BoxBlur { radius, iterations, direction, repeat_edge_pixels } => formatter
                .debug_struct("BoxBlur")
                .field("radius", radius)
                .field("iterations", iterations)
                .field("direction", direction)
                .field("repeat_edge_pixels", repeat_edge_pixels)
                .finish(),
            Self::BlackAndWhite { grade } => {
                formatter.debug_struct("BlackAndWhite").field("grade", grade).finish()
            }
            Self::ShiftChannels { grade } => {
                formatter.debug_struct("ShiftChannels").field("grade", grade).finish()
            }
            Self::FindEdges { grade } => {
                formatter.debug_struct("FindEdges").field("grade", grade).finish()
            }
            Self::Posterize { grade } => {
                formatter.debug_struct("Posterize").field("grade", grade).finish()
            }
            Self::MotionTile { grade } => {
                formatter.debug_struct("MotionTile").field("grade", grade).finish()
            }
            Self::Kaleidoscope { grade } => {
                formatter.debug_struct("Kaleidoscope").field("grade", grade).finish()
            }
            Self::Bevel { grade } => formatter.debug_struct("Bevel").field("grade", grade).finish(),
            Self::Scatter { grade } => {
                formatter.debug_struct("Scatter").field("grade", grade).finish()
            }
            Self::BrushStrokes { grade } => {
                formatter.debug_struct("BrushStrokes").field("grade", grade).finish()
            }
            Self::Mosaic { grade } => {
                formatter.debug_struct("Mosaic").field("grade", grade).finish()
            }
            Self::Threshold { grade } => {
                formatter.debug_struct("Threshold").field("grade", grade).finish()
            }
            Self::Tint { grade } => formatter.debug_struct("Tint").field("grade", grade).finish(),
            Self::Vibrance { grade } => {
                formatter.debug_struct("Vibrance").field("grade", grade).finish()
            }
            Self::Tritone { grade } => {
                formatter.debug_struct("Tritone").field("grade", grade).finish()
            }
            Self::RadialBlur { grade } => {
                formatter.debug_struct("RadialBlur").field("grade", grade).finish()
            }
            Self::Mirror { grade } => {
                formatter.debug_struct("Mirror").field("grade", grade).finish()
            }
            Self::Convolution { grade } => {
                formatter.debug_struct("Convolution").field("grade", grade).finish()
            }
            Self::PolarCoordinates { grade } => {
                formatter.debug_struct("PolarCoordinates").field("grade", grade).finish()
            }
            Self::Flip { grade } => formatter.debug_struct("Flip").field("grade", grade).finish(),
            Self::Ripple { grade } => {
                formatter.debug_struct("Ripple").field("grade", grade).finish()
            }
            Self::WaveWarp { grade } => {
                formatter.debug_struct("WaveWarp").field("grade", grade).finish()
            }
            Self::Transform { grade } => {
                formatter.debug_struct("Transform").field("grade", grade).finish()
            }
            Self::StabilizationWarp { warp } => {
                formatter.debug_struct("StabilizationWarp").field("warp", warp).finish()
            }
            Self::CornerPin { grade } => {
                formatter.debug_struct("CornerPin").field("grade", grade).finish()
            }
            Self::TurbulentDisplace { grade } => {
                formatter.debug_struct("TurbulentDisplace").field("grade", grade).finish()
            }
            Self::Deband { grade } => {
                formatter.debug_struct("Deband").field("grade", grade).finish()
            }
            Self::Ramp { grade } => formatter.debug_struct("Ramp").field("grade", grade).finish(),
            Self::Glow { grade } => formatter.debug_struct("Glow").field("grade", grade).finish(),
            Self::FractalNoise { grade } => {
                formatter.debug_struct("FractalNoise").field("grade", grade).finish()
            }
            Self::Keylight { grade } => {
                formatter.debug_struct("Keylight").field("grade", grade).finish()
            }
            Self::MatteRefine { grade } => {
                formatter.debug_struct("MatteRefine").field("grade", grade).finish()
            }
            Self::Arithmetic { grade } => {
                formatter.debug_struct("Arithmetic").field("grade", grade).finish()
            }
            Self::LeaveColor { grade } => {
                formatter.debug_struct("LeaveColor").field("grade", grade).finish()
            }
            Self::ChangeToColor { grade } => {
                formatter.debug_struct("ChangeToColor").field("grade", grade).finish()
            }
            Self::BroadcastSafe { grade } => {
                formatter.debug_struct("BroadcastSafe").field("grade", grade).finish()
            }
            Self::HdrToneMapping { grade } => {
                formatter.debug_struct("HdrToneMapping").field("grade", grade).finish()
            }
            Self::Choker { grade } => {
                formatter.debug_struct("Choker").field("grade", grade).finish()
            }
            Self::TestSignals { grade } => {
                formatter.debug_struct("TestSignals").field("grade", grade).finish()
            }
            Self::FourColorGradient { grade } => {
                formatter.debug_struct("FourColorGradient").field("grade", grade).finish()
            }
            Self::ColorBalance { grade } => {
                formatter.debug_struct("ColorBalance").field("grade", grade).finish()
            }
            Self::Minimax { grade } => {
                formatter.debug_struct("Minimax").field("grade", grade).finish()
            }
            Self::SpillSuppressor { grade } => {
                formatter.debug_struct("SpillSuppressor").field("grade", grade).finish()
            }
            Self::ChannelBlur { grade } => {
                formatter.debug_struct("ChannelBlur").field("grade", grade).finish()
            }
            Self::Median { grade } => {
                formatter.debug_struct("Median").field("grade", grade).finish()
            }
            Self::SelectiveColor { grade } => {
                formatter.debug_struct("SelectiveColor").field("grade", grade).finish()
            }
            Self::RoughenEdges { grade } => {
                formatter.debug_struct("RoughenEdges").field("grade", grade).finish()
            }
            Self::EyedropperFill { grade } => {
                formatter.debug_struct("EyedropperFill").field("grade", grade).finish()
            }
            Self::Checkerboard { grade } => {
                formatter.debug_struct("Checkerboard").field("grade", grade).finish()
            }
            Self::CellPattern { grade } => {
                formatter.debug_struct("CellPattern").field("grade", grade).finish()
            }
            Self::Fractal { grade } => {
                formatter.debug_struct("Fractal").field("grade", grade).finish()
            }
            Self::Grid { grade } => formatter.debug_struct("Grid").field("grade", grade).finish(),
            Self::CircleEllipse { grade } => {
                formatter.debug_struct("CircleEllipse").field("grade", grade).finish()
            }
            Self::CircleEllipseV2 { grade } => {
                formatter.debug_struct("CircleEllipseV2").field("grade", grade).finish()
            }
            Self::Stroke { grade } => {
                formatter.debug_struct("Stroke").field("grade", grade).finish()
            }
            Self::ParticleSystem { particles, blend } => formatter
                .debug_struct("ParticleSystem")
                .field("particles", &particles.len())
                .field("blend", blend)
                .finish(),
            Self::MaskPathStroke { geometry } => {
                formatter.debug_struct("MaskPathStroke").field("geometry", geometry).finish()
            }
            Self::Vegas { grade, masks } => formatter
                .debug_struct("Vegas")
                .field("grade", grade)
                .field("masks", &masks.len())
                .finish(),
            Self::Fill { grade } => formatter.debug_struct("Fill").field("grade", grade).finish(),
            Self::DustScratches { grade } => {
                formatter.debug_struct("DustScratches").field("grade", grade).finish()
            }
            Self::KeyCleaner { grade } => {
                formatter.debug_struct("KeyCleaner").field("grade", grade).finish()
            }
            Self::LensDistortion { grade } => {
                formatter.debug_struct("LensDistortion").field("grade", grade).finish()
            }
            Self::LensFlare { grade } => {
                formatter.debug_struct("LensFlare").field("grade", grade).finish()
            }
            Self::Bulge { grade } => formatter.debug_struct("Bulge").field("grade", grade).finish(),
            Self::Split { grade } => formatter.debug_struct("Split").field("grade", grade).finish(),
            Self::LinearColorKey { grade } => {
                formatter.debug_struct("LinearColorKey").field("grade", grade).finish()
            }
            Self::Extract { grade } => {
                formatter.debug_struct("Extract").field("grade", grade).finish()
            }
            Self::ColorOffset { grade } => {
                formatter.debug_struct("ColorOffset").field("grade", grade).finish()
            }
            Self::BrightnessContrast { grade } => {
                formatter.debug_struct("BrightnessContrast").field("grade", grade).finish()
            }
            Self::Levels { grade } => {
                formatter.debug_struct("Levels").field("grade", grade).finish()
            }
            Self::Offset { grade } => {
                formatter.debug_struct("Offset").field("grade", grade).finish()
            }
            Self::Twirl { grade } => formatter.debug_struct("Twirl").field("grade", grade).finish(),
            Self::Spherize { grade } => {
                formatter.debug_struct("Spherize").field("grade", grade).finish()
            }
            Self::Magnify { grade } => {
                formatter.debug_struct("Magnify").field("grade", grade).finish()
            }
            Self::Dent { grade } => formatter.debug_struct("Dent").field("grade", grade).finish(),
            Self::Warp { grade } => formatter.debug_struct("Warp").field("grade", grade).finish(),
            Self::GridWarp { grade } => {
                formatter.debug_struct("GridWarp").field("grade", grade).finish()
            }
            Self::BezierWarp { grade } => {
                formatter.debug_struct("BezierWarp").field("grade", grade).finish()
            }
            Self::VrConverter { grade } => {
                formatter.debug_tuple("VrConverter").field(grade).finish()
            }
            Self::VrRotateSphere { grade } => {
                formatter.debug_struct("VrRotateSphere").field("grade", grade).finish()
            }
            Self::VrSphereToPlane { grade } => {
                formatter.debug_struct("VrSphereToPlane").field("grade", grade).finish()
            }
            Self::VrProject2D { grade } => {
                formatter.debug_struct("VrProject2D").field("grade", grade).finish()
            }
            Self::WireRemoval { grade } => {
                formatter.debug_struct("WireRemoval").field("grade", grade).finish()
            }
            Self::Noise { grade } => formatter.debug_struct("Noise").field("grade", grade).finish(),
            Self::ColorEmboss { grade } => {
                formatter.debug_struct("ColorEmboss").field("grade", grade).finish()
            }
            Self::Emboss { grade } => {
                formatter.debug_struct("Emboss").field("grade", grade).finish()
            }
            Self::DropShadow { grade } => {
                formatter.debug_struct("DropShadow").field("grade", grade).finish()
            }
            Self::ChannelMixer { grade } => {
                formatter.debug_struct("ChannelMixer").field("grade", grade).finish()
            }
            Self::DirectionalBlur { length, direction_degrees } => formatter
                .debug_struct("DirectionalBlur")
                .field("length", length)
                .field("direction_degrees", direction_degrees)
                .finish(),
            Self::HueSaturation { grade } => {
                formatter.debug_struct("HueSaturation").field("grade", grade).finish()
            }
            Self::UnsharpMask { gain, radius, threshold } => formatter
                .debug_struct("UnsharpMask")
                .field("gain", gain)
                .field("radius", radius)
                .field("threshold", threshold)
                .finish(),
            Self::Crop { left, top, right, bottom } => formatter
                .debug_struct("Crop")
                .field("left", left)
                .field("top", top)
                .field("right", right)
                .field("bottom", bottom)
                .finish(),
            Self::TemporalFrameBlend { sample_offset, mix } => formatter
                .debug_struct("TemporalFrameBlend")
                .field("sample_offset", sample_offset)
                .field("mix", mix)
                .finish(),
            Self::TemporalFrameResample { first, following, weight } => formatter
                .debug_struct("TemporalFrameResample")
                .field("first", first)
                .field("following", following)
                .field("weight", weight)
                .finish(),
            Self::TemporalGrain { grade } => {
                formatter.debug_tuple("TemporalGrain").field(grade).finish()
            }
            Self::MotionBlur { grade } => formatter.debug_tuple("MotionBlur").field(grade).finish(),
            Self::MotionDeblur { grade } => {
                formatter.debug_tuple("MotionDeblur").field(grade).finish()
            }
            Self::Deflicker { grade } => {
                formatter.debug_struct("Deflicker").field("grade", grade).finish()
            }
            Self::SimpleWireRemoval { grade, frame_shift } => formatter
                .debug_struct("SimpleWireRemoval")
                .field("grade", grade)
                .field("frame_shift", frame_shift)
                .finish(),
            Self::SpatialGrain { grade } => {
                formatter.debug_tuple("SpatialGrain").field(grade).finish()
            }
            Self::RemoveColorMatting { grade } => {
                formatter.debug_struct("RemoveColorMatting").field("grade", grade).finish()
            }
            Self::PhotoFilter { grade } => {
                formatter.debug_struct("PhotoFilter").field("grade", grade).finish()
            }
            Self::JpegDamage { grade } => {
                formatter.debug_struct("JpegDamage").field("grade", grade).finish()
            }
            Self::Colorama { grade } => {
                formatter.debug_struct("Colorama").field("grade", grade).finish()
            }
            Self::ChannelCombiner { grade } => {
                formatter.debug_struct("ChannelCombiner").field("grade", grade).finish()
            }
            Self::BilateralBlur { grade } => {
                formatter.debug_struct("BilateralBlur").field("grade", grade).finish()
            }
            Self::SmartBlur { grade } => {
                formatter.debug_struct("SmartBlur").field("grade", grade).finish()
            }
            Self::Deinterlace { grade } => {
                formatter.debug_struct("Deinterlace").field("grade", grade).finish()
            }
            Self::Watercolor { grade } => {
                formatter.debug_struct("Watercolor").field("grade", grade).finish()
            }
            Self::Scanlines { grade } => {
                formatter.debug_struct("Scanlines").field("grade", grade).finish()
            }
            Self::Abstraction { grade } => {
                formatter.debug_struct("Abstraction").field("grade", grade).finish()
            }
            Self::Cartoon { grade } => {
                formatter.debug_struct("Cartoon").field("grade", grade).finish()
            }
            Self::LightLeak { grade } => {
                formatter.debug_struct("LightLeak").field("grade", grade).finish()
            }
            Self::Highlight { grade } => {
                formatter.debug_struct("Highlight").field("grade", grade).finish()
            }
            Self::ColorDifferenceKey { grade } => {
                formatter.debug_struct("ColorDifferenceKey").field("grade", grade).finish()
            }
            Self::CineonConverter { grade } => {
                formatter.debug_struct("CineonConverter").field("grade", grade).finish()
            }
            Self::ChromaticAdaptation { grade } => {
                formatter.debug_struct("ChromaticAdaptation").field("grade", grade).finish()
            }
            Self::StarBurst { grade } => {
                formatter.debug_struct("StarBurst").field("grade", grade).finish()
            }
            Self::ColorSpaceTransform { grade } => {
                formatter.debug_struct("ColorSpaceTransform").field("grade", grade).finish()
            }
            Self::OcioColorSpaceTransform { route } => {
                formatter.debug_struct("OcioColorSpaceTransform").field("route", route).finish()
            }
            Self::ColorProfileConverter { lut, sqrt_input } => formatter
                .debug_struct("ColorProfileConverter")
                .field("lut", lut)
                .field("sqrt_input", sqrt_input)
                .finish(),
            Self::AcesTransform { grade } => {
                formatter.debug_struct("AcesTransform").field("grade", grade).finish()
            }
            Self::LightSweep { grade } => {
                formatter.debug_struct("LightSweep").field("grade", grade).finish()
            }
            Self::Beam { grade } => formatter.debug_struct("Beam").field("grade", grade).finish(),
            Self::Strobe { grade } => {
                formatter.debug_struct("Strobe").field("grade", grade).finish()
            }
            Self::RadialShadow { grade } => {
                formatter.debug_struct("RadialShadow").field("grade", grade).finish()
            }
            Self::FilmLook { grade } => {
                formatter.debug_struct("FilmLook").field("grade", grade).finish()
            }
            Self::ZoomBlur { grade } => {
                formatter.debug_struct("ZoomBlur").field("grade", grade).finish()
            }
            Self::PageTurn { grade } => {
                formatter.debug_struct("PageTurn").field("grade", grade).finish()
            }
            Self::DifferenceMatte { grade } => {
                formatter.debug_struct("DifferenceMatte").field("grade", grade).finish()
            }
            Self::Blend { grade } => formatter.debug_struct("Blend").field("grade", grade).finish(),
            Self::SetChannels { grade } => {
                formatter.debug_struct("SetChannels").field("grade", grade).finish()
            }
            Self::AnaglyphStereo { grade } => {
                formatter.debug_struct("AnaglyphStereo").field("grade", grade).finish()
            }
            Self::Calculations { grade } => {
                formatter.debug_struct("Calculations").field("grade", grade).finish()
            }
            Self::CompoundArithmetic { grade } => {
                formatter.debug_struct("CompoundArithmetic").field("grade", grade).finish()
            }
            Self::CompoundBlur { grade } => {
                formatter.debug_struct("CompoundBlur").field("grade", grade).finish()
            }
            Self::Texturize { grade } => {
                formatter.debug_struct("Texturize").field("grade", grade).finish()
            }
            Self::PictureInPicture { grade } => {
                formatter.debug_struct("PictureInPicture").field("grade", grade).finish()
            }
            Self::InnerOuterKey { grade } => {
                formatter.debug_struct("InnerOuterKey").field("grade", grade).finish()
            }
            Self::Shape { grade } => formatter.debug_struct("Shape").field("grade", grade).finish(),
            Self::SolidComposite { grade } => {
                formatter.debug_struct("SolidComposite").field("grade", grade).finish()
            }
            Self::ChromaticAberrationRemoval { grade } => formatter
                .debug_struct("ChromaticAberrationRemoval")
                .field("grade", grade)
                .finish(),
            Self::Basic3D { grade } => {
                formatter.debug_struct("Basic3D").field("grade", grade).finish()
            }
            Self::CameraView { grade } => {
                formatter.debug_struct("CameraView").field("grade", grade).finish()
            }
            Self::BlankingFill { grade } => {
                formatter.debug_struct("BlankingFill").field("grade", grade).finish()
            }
            Self::SetMatte { grade } => {
                formatter.debug_struct("SetMatte").field("grade", grade).finish()
            }
            Self::DisplacementMap { grade } => {
                formatter.debug_struct("DisplacementMap").field("grade", grade).finish()
            }
            Self::GrowBounds { grade } => {
                formatter.debug_struct("GrowBounds").field("grade", grade).finish()
            }
            Self::Smear { grade } => formatter.debug_struct("Smear").field("grade", grade).finish(),
            Self::Reshape { grade } => {
                formatter.debug_struct("Reshape").field("grade", grade).finish()
            }
            Self::DetailPreservingUpscale { grade } => {
                formatter.debug_struct("DetailPreservingUpscale").field("grade", grade).finish()
            }
            Self::VectorBlur { grade } => {
                formatter.debug_struct("VectorBlur").field("grade", grade).finish()
            }
            Self::LightRays { grade } => {
                formatter.debug_struct("LightRays").field("grade", grade).finish()
            }
            Self::CameraLensBlur { grade } => {
                formatter.debug_struct("CameraLensBlur").field("grade", grade).finish()
            }
            Self::DepthBlur { grade } => {
                formatter.debug_struct("DepthBlur").field("grade", grade).finish()
            }
            Self::AdvancedLightning { grade } => {
                formatter.debug_struct("AdvancedLightning").field("grade", grade).finish()
            }
            Self::EnvironmentMap { grade } => {
                formatter.debug_struct("EnvironmentMap").field("grade", grade).finish()
            }
            Self::SurfaceMap { grade } => {
                formatter.debug_struct("SurfaceMap").field("grade", grade).finish()
            }
            Self::LightingEffects { grade } => {
                formatter.debug_struct("LightingEffects").field("grade", grade).finish()
            }
            Self::Paint { grade } => formatter.debug_struct("Paint").field("grade", grade).finish(),
            Self::Liquify { grade } => {
                formatter.debug_struct("Liquify").field("grade", grade).finish()
            }
            Self::FilmDamage { grade } => {
                formatter.debug_struct("FilmDamage").field("grade", grade).finish()
            }
            Self::TimeDisplacement { grade } => {
                formatter.debug_tuple("TimeDisplacement").field(grade).finish()
            }
            Self::WaveWorld { grade } => {
                formatter.debug_struct("WaveWorld").field("grade", grade).finish()
            }
            Self::Fog3D { grade } => formatter.debug_struct("Fog3D").field("grade", grade).finish(),
            Self::ChannelExtract { grade } => {
                formatter.debug_struct("ChannelExtract").field("grade", grade).finish()
            }
            Self::AmbientOcclusion { grade } => {
                formatter.debug_struct("AmbientOcclusion").field("grade", grade).finish()
            }
            Self::MultiIdMatte { grade, .. } => {
                formatter.debug_struct("MultiIdMatte").field("grade", grade).finish()
            }
            Self::DataMatte { grade } => {
                formatter.debug_struct("DataMatte").field("grade", grade).finish()
            }
            Self::FieldDepth { grade } => {
                formatter.debug_struct("FieldDepth").field("grade", grade).finish()
            }
            Self::CleanPlate { grade } => {
                formatter.debug_struct("CleanPlate").field("grade", grade).finish()
            }
            Self::DeadPixelFixer { grade } => {
                formatter.debug_struct("DeadPixelFixer").field("grade", grade).finish()
            }
            Self::Glass { grade, lighting, projection } => formatter
                .debug_struct("Glass")
                .field("grade", grade)
                .field("lighting", lighting)
                .field("projection", projection)
                .finish(),
            Self::Caustics { grade } => {
                formatter.debug_struct("Caustics").field("grade", grade).finish()
            }
            Self::MotionWarp { grade } => {
                formatter.debug_struct("MotionWarp").field("grade", grade).finish()
            }
            Self::PointTrails { grade } => {
                formatter.debug_struct("PointTrails").field("grade", grade).finish()
            }
            Self::Foam { grade } => {
                formatter.debug_struct("Foam").field("bubbles", &grade.bubble_count()).finish()
            }
            Self::CardDance { grade } => {
                formatter.debug_struct("CardDance").field("grade", grade).finish()
            }
            Self::Shatter { grade } => {
                formatter.debug_struct("Shatter").field("grade", grade).finish()
            }
            Self::VideoCollage { grade } => {
                formatter.debug_struct("VideoCollage").field("grade", grade).finish()
            }
            Self::Equalize { grade } => {
                formatter.debug_struct("Equalize").field("grade", grade).finish()
            }
            Self::AutoCorrect { grade } => {
                formatter.debug_struct("AutoCorrect").field("grade", grade).finish()
            }
            Self::AutoCorrectTemporal { grade, plan } => formatter
                .debug_struct("AutoCorrectTemporal")
                .field("grade", grade)
                .field("plan", plan)
                .finish(),
            Self::PaintBucket { grade } => {
                formatter.debug_struct("PaintBucket").field("grade", grade).finish()
            }
            Self::PixelPolly { grade } => {
                formatter.debug_struct("PixelPolly").field("grade", grade).finish()
            }
            Self::BallAction { grade } => {
                formatter.debug_struct("BallAction").field("grade", grade).finish()
            }
            Self::Plasma { grade } => {
                formatter.debug_struct("Plasma").field("grade", grade).finish()
            }
            Self::Lut3D { lut, intensity, options } => formatter
                .debug_struct("Lut3D")
                .field("semantic_fingerprint", lut.semantic_fingerprint())
                .field("intensity", intensity)
                .field("options", options)
                .finish(),
            Self::Custom { key, params, cache_key, cache_policy, processor } => formatter
                .debug_struct("Custom")
                .field("key", key)
                .field("params", params)
                .field("cache_key", cache_key)
                .field("cache_policy", cache_policy)
                .field(
                    "processor_revision",
                    &processor.as_ref().map(CustomEffectProcessorBinding::revision),
                )
                .finish(),
        }
    }
}

pub(crate) type EffectBinaryParameters = BTreeMap<ParameterId, EffectBinaryParameter>;

#[derive(Clone)]
pub(crate) struct EffectBinaryParameter {
    pub(crate) value: ParameterBytes,
    pub(crate) curve: Option<Arc<EffectBinaryCurve>>,
}

/// Immutable snapshot of an enabled, exact-hold Bytes curve.
#[derive(Debug)]
pub struct EffectBinaryCurve {
    property: AnimatedProperty,
    digest: [u8; 32],
    payload_bytes: usize,
}

impl EffectBinaryCurve {
    /// Capture an enabled animated Bytes property, preserving its immutable keys.
    pub fn from_property(property: &AnimatedProperty) -> Option<Self> {
        if !matches!(property.static_value(), PropertyValue::Bytes(_)) || !property.is_enabled() {
            return None;
        }
        let [channel] = property.channels() else {
            return None;
        };
        let keys = channel.keyframes();
        if keys.is_empty()
            || keys.iter().any(|key| !matches!(key.value, AnimationChannelValue::Bytes(_)))
        {
            return None;
        }
        let mut curve = Self {
            property: property.clone(),
            digest: [0; 32],
            payload_bytes: 0,
        };
        curve.payload_bytes = curve.keys().fold(0_usize, |bytes, (_, key)| {
            bytes.saturating_add(key.as_slice().len())
        });
        curve.digest =
            Self::content_digest(curve.keys().map(|(time, value)| (time, value.sha256())));
        Some(curve)
    }

    /// Exact author times and opaque payloads, in increasing time order.
    pub fn keys(&self) -> impl ExactSizeIterator<Item = (TimelineTime, &ParameterBytes)> {
        self.property.channels()[0].keyframes().iter().map(|key| {
            let AnimationChannelValue::Bytes(value) = &key.value else {
                unreachable!("a validated binary channel contains only Bytes keys");
            };
            (key.time, value)
        })
    }

    /// Total opaque key payload size before transport.
    pub fn payload_bytes(&self) -> usize {
        self.payload_bytes
    }

    /// Content identity independent of allocations and the sampled frame.
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Shared identity algorithm for an ordered, validated key list.
    pub fn content_digest(keys: impl IntoIterator<Item = (TimelineTime, [u8; 32])>) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"mondrian-held-binary-curve-v1");
        for (time, payload_digest) in keys {
            digest.update(time.numerator().to_le_bytes());
            digest.update(time.denominator().to_le_bytes());
            digest.update(payload_digest);
        }
        digest.finalize().into()
    }
}

impl PartialEq for EffectBinaryCurve {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

fn binary_value_at(property: &AnimatedProperty, time: TimelineTime) -> ParameterBytes {
    let PropertyValue::Bytes(value) = property.evaluate(time) else {
        unreachable!("a validated binary property always evaluates to Bytes");
    };
    value
}

/// Bind each binary parameter's immutable author state once for a prepared program.
pub(crate) fn bind_binary_parameters(
    properties: &PropertyBag,
) -> Option<Arc<EffectBinaryParameters>> {
    let values = properties
        .iter()
        .filter_map(|(_, property)| {
            if !matches!(property.static_value(), PropertyValue::Bytes(_)) {
                return None;
            }
            let curve = EffectBinaryCurve::from_property(property).map(Arc::new);
            Some((
                property.descriptor.parameter_id().clone(),
                EffectBinaryParameter {
                    value: binary_value_at(property, TimelineTime::ZERO),
                    curve,
                },
            ))
        })
        .collect::<EffectBinaryParameters>();
    (!values.is_empty()).then(|| Arc::new(values))
}

/// Replace only the sampled values, keeping the prepared curve and its identity.
pub(crate) fn sample_binary_parameters(
    prepared: Option<&EffectBinaryParameters>,
    time: TimelineTime,
) -> Option<Arc<EffectBinaryParameters>> {
    let prepared = prepared?;
    if time == TimelineTime::ZERO || !prepared.values().any(|parameter| parameter.curve.is_some()) {
        return None;
    }
    let mut sampled = prepared.clone();
    for parameter in sampled.values_mut() {
        if let Some(curve) = &parameter.curve {
            parameter.value = binary_value_at(&curve.property, time);
        }
    }
    Some(Arc::new(sampled))
}

/// Immutable in-process processor implementation retained by executable IR.
#[derive(Clone)]
pub struct CustomEffectProcessorBinding {
    alpha_contract: crate::EffectAlphaContract,
    input_role: crate::EffectFloatProcessorInputRole,
    image_scale_requirement: crate::EffectImageScaleRequirement,
    requires_input_service: bool,
    supports_image_layout: bool,
    supports_image_output: bool,
    supports_interactive_preview: bool,
    permits_independent_cpu_owners: bool,
    revision: u64,
    processor: CustomEffectProcessor,
    runtime_owner: Option<CustomEffectRuntimeOwner>,
    occurrence_id: Option<crate::EffectProcessorOccurrenceId>,
    named_inputs: Option<crate::EffectProcessorNamedInputBinding>,
    project_geometry: Option<EffectProjectGeometry>,
    binary_parameters: Option<Arc<EffectBinaryParameters>>,
}

#[derive(Clone)]
enum CustomEffectProcessor {
    Rgba8(CustomEffectRenderProcessor),
    Float32(CustomEffectFloatRenderProcessor),
    Float32Factory(Arc<dyn crate::EffectFloatProcessorFactory>),
}

static NEXT_CUSTOM_PROCESSOR_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct CustomEffectRuntimeOwner {
    effect_key: String,
    definition_registry_revision: u64,
    contract: EffectExtensionContract,
}

impl CustomEffectProcessorBinding {
    /// Whether the retained provider supports simultaneous CPU frame owners.
    pub const fn permits_independent_cpu_owners(&self) -> bool {
        self.permits_independent_cpu_owners
    }

    pub(crate) fn new(processor: CustomEffectRenderProcessor) -> Self {
        Self {
            alpha_contract: crate::EffectAlphaContract::COVERAGE_OPERATION,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            image_scale_requirement: crate::EffectImageScaleRequirement::Any,
            requires_input_service: false,
            supports_image_layout: false,
            supports_image_output: false,
            supports_interactive_preview: false,
            permits_independent_cpu_owners: false,
            revision: NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
            processor: CustomEffectProcessor::Rgba8(processor),
            runtime_owner: None,
            occurrence_id: None,
            named_inputs: None,
            project_geometry: None,
            binary_parameters: None,
        }
    }

    pub(crate) fn new_f32(processor: CustomEffectFloatRenderProcessor) -> Self {
        Self {
            alpha_contract: crate::EffectAlphaContract::COVERAGE_OPERATION,
            input_role: crate::EffectFloatProcessorInputRole::SingleImage,
            image_scale_requirement: crate::EffectImageScaleRequirement::Any,
            requires_input_service: false,
            supports_image_layout: false,
            supports_image_output: false,
            supports_interactive_preview: false,
            permits_independent_cpu_owners: false,
            revision: NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
            processor: CustomEffectProcessor::Float32(processor),
            runtime_owner: None,
            occurrence_id: None,
            named_inputs: None,
            project_geometry: None,
            binary_parameters: None,
        }
    }

    /// Immutable alpha declaration retained by the compiled provider binding.
    pub const fn alpha_contract(&self) -> crate::EffectAlphaContract {
        self.alpha_contract
    }

    /// Immutable image arity retained with the provider declaration.
    pub const fn input_role(&self) -> crate::EffectFloatProcessorInputRole {
        self.input_role
    }

    /// Immutable render-scale restriction retained with the provider declaration.
    pub const fn image_scale_requirement(&self) -> crate::EffectImageScaleRequirement {
        self.image_scale_requirement
    }

    /// Process-local implementation revision used by graph/cache identity.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Frozen additional-input dependency declaration of this provider.
    pub const fn requires_input_service(&self) -> bool {
        self.requires_input_service
    }

    /// Frozen optional allocation-query capability; this does not grant execution.
    pub const fn supports_image_layout(&self) -> bool {
        self.supports_image_layout
    }

    /// Frozen complete-image output capability, separate from layout queries.
    pub const fn supports_image_output(&self) -> bool {
        self.supports_image_output
    }

    pub(crate) const fn supports_interactive_preview(&self) -> bool {
        self.supports_interactive_preview
    }

    pub(crate) fn rgba8_processor(&self) -> Option<&CustomEffectRenderProcessor> {
        match &self.processor {
            CustomEffectProcessor::Rgba8(processor) => Some(processor),
            CustomEffectProcessor::Float32(_) | CustomEffectProcessor::Float32Factory(_) => None,
        }
    }

    pub(crate) fn float32_processor(&self) -> Option<&CustomEffectFloatRenderProcessor> {
        match &self.processor {
            CustomEffectProcessor::Rgba8(_) | CustomEffectProcessor::Float32Factory(_) => None,
            CustomEffectProcessor::Float32(processor) => Some(processor),
        }
    }

    /// Author identity of the exact compiled occurrence, when compiler-bound.
    pub const fn occurrence_id(&self) -> Option<EffectId> {
        match self.occurrence_id {
            Some(crate::EffectProcessorOccurrenceId::Effect(id)) => Some(id),
            _ => None,
        }
    }

    /// Actual author family retained by a compiled provider. A Transition never
    /// acquires an invented EffectId or a Clip Definition stage.
    pub const fn author_occurrence_id(&self) -> Option<crate::EffectProcessorOccurrenceId> {
        self.occurrence_id
    }

    pub fn named_inputs(&self) -> Option<&crate::EffectProcessorNamedInputBinding> {
        self.named_inputs.as_ref()
    }

    /// Freeze a host compiler's named-image recipe. This is an executable
    /// binding, not author state, a registry or a native instance. The original
    /// host source service must additionally validate the binding's compiler
    /// origin and frame scope before resolving any of its slots.
    /// As with standalone IR, this constructor has no registered extension fault
    /// policy. A Product definition compiler must retain that original policy.
    pub fn bind_named_float_factory(
        factory: Arc<dyn crate::EffectFloatProcessorFactory>,
        occurrence: crate::EffectProcessorOccurrenceId,
        clock: crate::EffectProcessorInputClock,
        project_geometry: Option<EffectProjectGeometry>,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::bind_named_float_factory_with_revision(
            factory,
            NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
            occurrence,
            clock,
            project_geometry,
        )
    }

    fn bind_named_float_factory_with_revision(
        factory: Arc<dyn crate::EffectFloatProcessorFactory>,
        revision: u64,
        occurrence: crate::EffectProcessorOccurrenceId,
        clock: crate::EffectProcessorInputClock,
        project_geometry: Option<EffectProjectGeometry>,
    ) -> Result<Self, EffectGraphBuildError> {
        let crate::EffectFloatProcessorInputRole::NamedImages(slots) = factory.input_role() else {
            return Err(EffectGraphBuildError::InvalidExecutionContract {
                reason: "named binding requires an explicit named-image provider role".into(),
            });
        };
        let alpha_contract = factory.alpha_contract();
        if factory.occurrence_kind() != occurrence.kind()
            || !factory.requires_input_service()
            || !alpha_contract.is_valid_named()
            || (occurrence.kind() == crate::EffectProcessorOccurrenceKind::VideoTransition
                && clock != crate::EffectProcessorInputClock::Sequence)
        {
            return Err(EffectGraphBuildError::InvalidExecutionContract {
                reason: "named provider family, clock or explicit image contract is invalid".into(),
            });
        }
        Ok(Self {
            alpha_contract,
            input_role: crate::EffectFloatProcessorInputRole::NamedImages(slots),
            image_scale_requirement: factory.image_scale_requirement(),
            requires_input_service: true,
            supports_image_layout: factory.supports_image_layout(),
            supports_image_output: factory.supports_image_output(),
            supports_interactive_preview: factory.supports_interactive_preview(),
            permits_independent_cpu_owners: factory.permits_independent_cpu_owners(),
            revision,
            processor: CustomEffectProcessor::Float32Factory(factory),
            runtime_owner: None,
            occurrence_id: Some(occurrence),
            named_inputs: Some(crate::EffectProcessorNamedInputBinding::new(
                occurrence,
                slots,
                clock,
                alpha_contract.inputs(),
            )),
            project_geometry,
            binary_parameters: None,
        })
    }

    /// Compiler-bound owner coordinates; absent for standalone literal effects.
    pub const fn project_geometry(&self) -> Option<EffectProjectGeometry> {
        self.project_geometry
    }

    pub(crate) fn float32_factory(&self) -> Option<&Arc<dyn crate::EffectFloatProcessorFactory>> {
        if let CustomEffectProcessor::Float32Factory(factory) = &self.processor {
            Some(factory)
        } else {
            None
        }
    }

    /// A provider cannot change any declaration after its binding is frozen.
    pub(crate) fn factory_contract_matches(&self) -> bool {
        self.float32_factory().is_none_or(|factory| {
            factory.occurrence_kind()
                == self
                    .occurrence_id
                    .map_or(crate::EffectProcessorOccurrenceKind::Effect, |id| id.kind())
                && factory.input_role() == self.input_role
                && factory.alpha_contract() == self.alpha_contract
                && factory.image_scale_requirement() == self.image_scale_requirement
                && factory.requires_input_service() == self.requires_input_service
                && factory.supports_image_layout() == self.supports_image_layout
                && factory.supports_image_output() == self.supports_image_output
                && factory.supports_interactive_preview() == self.supports_interactive_preview
                && factory.permits_independent_cpu_owners() == self.permits_independent_cpu_owners
        })
    }

    /// Complete image producers have no eager graph input. Named producers
    /// additionally require the real compiler's slot/occurrence proof; a
    /// factory's arity declaration alone never grants input-service access.
    pub(crate) fn image_source_contract(&self) -> Option<crate::EffectAlphaContract> {
        if self.float32_factory().is_none() || !self.factory_contract_matches() {
            return None;
        }
        let valid = match self.input_role {
            crate::EffectFloatProcessorInputRole::NoImage => {
                self.named_inputs.is_none() && self.alpha_contract.is_valid_source()
            }
            crate::EffectFloatProcessorInputRole::NamedImages(_) => {
                // Clip graphs carry Effect occurrences. VideoTransition keeps
                // its separate original two-endpoint execution contract.
                self.occurrence_id().is_some() && self.checked_named_inputs().is_some()
            }
            crate::EffectFloatProcessorInputRole::SingleImage => false,
        };
        valid.then_some(self.alpha_contract)
    }

    pub(crate) fn checked_named_inputs(&self) -> Option<&crate::EffectProcessorNamedInputBinding> {
        let crate::EffectFloatProcessorInputRole::NamedImages(slots) = self.input_role else {
            return None;
        };
        self.named_inputs.as_ref().filter(|input| {
            self.requires_input_service
                && self.alpha_contract.is_valid_named()
                && self.author_occurrence_id() == Some(input.occurrence_id())
                && slots == input.slot_count()
                && self.alpha_contract.inputs() == input.alpha_formats()
        })
    }

    pub(crate) fn supports_float32(&self) -> bool {
        !matches!(self.processor, CustomEffectProcessor::Rgba8(_))
    }

    pub(crate) fn execution_modes(&self) -> crate::EffectExecutionModes {
        match self.processor {
            CustomEffectProcessor::Rgba8(_) => crate::EffectExecutionModes::CPU_U8,
            CustomEffectProcessor::Float32(_) | CustomEffectProcessor::Float32Factory(_) => {
                crate::EffectExecutionModes::CPU_F32
            }
        }
    }

    pub(crate) fn with_runtime_owner(
        &self,
        effect_key: &str,
        occurrence_id: EffectId,
        definition_registry_revision: u64,
        contract: Option<&EffectExtensionContract>,
        project_geometry: Option<EffectProjectGeometry>,
    ) -> Self {
        Self {
            alpha_contract: self.alpha_contract,
            input_role: self.input_role,
            image_scale_requirement: self.image_scale_requirement,
            requires_input_service: self.requires_input_service,
            supports_image_layout: self.supports_image_layout,
            supports_image_output: self.supports_image_output,
            supports_interactive_preview: self.supports_interactive_preview,
            permits_independent_cpu_owners: self.permits_independent_cpu_owners,
            revision: self.revision,
            processor: self.processor.clone(),
            occurrence_id: Some(occurrence_id.into()),
            named_inputs: self.named_inputs.clone(),
            project_geometry,
            binary_parameters: self.binary_parameters.clone(),
            runtime_owner: contract.cloned().map(|contract| CustomEffectRuntimeOwner {
                effect_key: effect_key.to_owned(),
                definition_registry_revision,
                contract,
            }),
        }
    }

    pub(crate) fn with_binary_parameters(
        mut self,
        values: Option<Arc<EffectBinaryParameters>>,
    ) -> Self {
        self.binary_parameters = values;
        self
    }

    pub(crate) fn binary_parameters(&self) -> Option<&EffectBinaryParameters> {
        self.binary_parameters.as_deref()
    }

    pub(crate) fn binary_parameters_retained_bytes(&self) -> usize {
        self.binary_parameters.as_ref().map_or(0, |values| {
            values.iter().fold(0_usize, |total, (id, parameter)| {
                let payload = parameter.curve.as_ref().map_or_else(
                    || parameter.value.as_slice().len(),
                    |curve| {
                        let mut owner = mondrian_core::AuthoringFootprintCollector::new();
                        owner.collect(&curve.property).map_or(usize::MAX, |()| {
                            usize::try_from(owner.finish().total_bytes())
                                .unwrap_or(usize::MAX)
                                .saturating_add(std::mem::size_of::<EffectBinaryCurve>())
                        })
                    },
                );
                total
                    .saturating_add(std::mem::size_of::<(ParameterId, EffectBinaryParameter)>())
                    .saturating_add(id.as_str().len())
                    .saturating_add(payload)
            })
        })
    }

    pub(crate) fn record_runtime_failure(&self, reason: impl Into<String>) {
        let Some(owner) = &self.runtime_owner else {
            return;
        };
        record_extension_runtime_failure(
            owner.effect_key.as_str(),
            owner.definition_registry_revision,
            Some(&owner.contract),
            reason,
        );
    }

    const fn runtime_owner_revision(&self) -> Option<u64> {
        match &self.runtime_owner {
            Some(owner) => Some(owner.definition_registry_revision),
            None => None,
        }
    }
}

impl std::fmt::Debug for CustomEffectProcessorBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CustomEffectProcessorBinding")
            .field("revision", &self.revision)
            .field("alpha_contract", &self.alpha_contract)
            .field("image_scale_requirement", &self.image_scale_requirement)
            .field("requires_input_service", &self.requires_input_service)
            .field("runtime_owner_revision", &self.runtime_owner_revision())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub struct EffectRenderPlan {
    pub ops: Vec<EffectRenderOp>,
}

impl EffectRenderPlan {
    pub fn is_identity(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn signature_hash(&self) -> u64 {
        use std::hash::Hasher;

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for op in &self.ops {
            op.hash_signature(&mut hasher);
        }
        hasher.finish()
    }
}

impl EffectRenderOp {
    pub fn cache_policy(&self) -> EffectCachePolicy {
        match self {
            EffectRenderOp::Grain { .. } | EffectRenderOp::FilmGrain { .. } => {
                EffectCachePolicy::FrameDependent
            }
            EffectRenderOp::Custom { processor: Some(binding), .. }
                if binding.requires_input_service() =>
            {
                EffectCachePolicy::Uncacheable
            }
            EffectRenderOp::Custom { cache_policy, .. } => *cache_policy,
            _ => EffectCachePolicy::Deterministic,
        }
    }

    pub fn estimated_cost(&self) -> u32 {
        match self {
            EffectRenderOp::ColorAdjust { .. } | EffectRenderOp::ExposureGrade { .. } => 1,
            EffectRenderOp::WhiteBalance { .. }
            | EffectRenderOp::WhiteBalanceWorkbook { .. }
            | EffectRenderOp::Primaries { .. }
            | EffectRenderOp::AscCdl { .. }
            | EffectRenderOp::GamutCompression { .. }
            | EffectRenderOp::HighlightRecovery { .. } => 1,
            EffectRenderOp::GamutLimiter { grade } => grade.estimated_cost(),
            EffectRenderOp::ShadowHighlight { .. } => crate::SHADOW_HIGHLIGHT_ESTIMATED_COST,
            // Stage-B: the Stage-A per-frame pipeline cost plus one pass
            // equivalent for every additional sampled frame's auto/scene scans.
            EffectRenderOp::ShadowHighlightTemporal { plan, .. } => {
                crate::SHADOW_HIGHLIGHT_ESTIMATED_COST
                    .saturating_add(u32::from(plan.len()).saturating_sub(1))
            }
            EffectRenderOp::ColorCompressor { grade } => grade.estimated_cost(),
            EffectRenderOp::GamutMapping { grade } => grade.estimated_cost(),
            EffectRenderOp::ThreeWayColor { grade } => grade.estimated_cost(),
            EffectRenderOp::LumetriColor { grade } => grade.estimated_cost(),
            EffectRenderOp::HdrGrading { .. } => 2,
            EffectRenderOp::ColorCurves { .. } => 3,
            EffectRenderOp::HueSaturationLightness { .. } => 2,
            EffectRenderOp::Qualifier { qualifier } => {
                4 + qualifier.denoise_radius() + qualifier.input_halo()
            }
            EffectRenderOp::QualifierKeyer { .. } => {
                crate::qualifier_keyer::QUALIFIER_KEYER_ESTIMATED_COST
            }
            EffectRenderOp::ChromaKey { .. } => 2,
            EffectRenderOp::ChromaKeyWorkbook { .. } => 3,
            EffectRenderOp::LumaKeyMatte { prepared } => 2 + prepared.required_input_halo_pixels(),
            EffectRenderOp::MattePreview { .. } => 1,
            EffectRenderOp::Vignette { .. } => 1,
            EffectRenderOp::VignetteControlled { .. } => 1,
            EffectRenderOp::Grain { .. } => 2,
            EffectRenderOp::FilmGrain { .. } => 2,
            EffectRenderOp::Crop { .. } => 1,
            EffectRenderOp::CropControlled { .. } => 2,
            EffectRenderOp::Invert { .. } => 1,
            EffectRenderOp::BoxBlur { .. } => 4,
            EffectRenderOp::BlackAndWhite { .. } => 2,
            EffectRenderOp::ShiftChannels { .. } => 1,
            EffectRenderOp::DirectionalBlur { .. } => 4,
            EffectRenderOp::ChannelMixer { .. } => 2,
            EffectRenderOp::DropShadow { .. } => 6,
            EffectRenderOp::FindEdges { .. } => 4,
            EffectRenderOp::Threshold { .. } => 1,
            EffectRenderOp::Equalize { .. } => 2,
            EffectRenderOp::AutoCorrect { .. } => 2,
            EffectRenderOp::AutoCorrectTemporal { plan, .. } => 1 + u32::from(plan.len()),
            EffectRenderOp::PaintBucket { .. } => 2,
            // Each active piece evaluates sixteen subpixel contributions.
            EffectRenderOp::PixelPolly { grade } => {
                if grade.time_seconds() < grade.start_time() {
                    1
                } else {
                    16
                }
            }
            EffectRenderOp::BallAction { .. } => 2,
            EffectRenderOp::Plasma { .. } => 10,
            EffectRenderOp::Tint { .. } => 1,
            EffectRenderOp::Vibrance { .. } => 1,
            EffectRenderOp::Tritone { .. } => 1,
            EffectRenderOp::RadialBlur { .. } => 5,
            EffectRenderOp::Mirror { .. } => 3,
            EffectRenderOp::Convolution { .. } => 3,
            EffectRenderOp::PolarCoordinates { .. } => 3,
            EffectRenderOp::Flip { .. } => 1,
            EffectRenderOp::Ripple { .. } => 2,
            EffectRenderOp::WaveWarp { .. } => 3,
            EffectRenderOp::Transform { .. } => 4,
            EffectRenderOp::StabilizationWarp { .. } => 3,
            EffectRenderOp::CornerPin { .. } => 4,
            EffectRenderOp::TurbulentDisplace { .. } => 5,
            EffectRenderOp::Deband { .. } => 3,
            EffectRenderOp::Ramp { .. } => 1,
            EffectRenderOp::Glow { .. } => 4,
            EffectRenderOp::FractalNoise { .. } => 5,
            EffectRenderOp::Keylight { .. } => 5,
            EffectRenderOp::MatteRefine { .. } => 6,
            EffectRenderOp::Arithmetic { .. } => 1,
            EffectRenderOp::LeaveColor { .. } => 2,
            EffectRenderOp::ChangeToColor { .. } => 2,
            EffectRenderOp::BroadcastSafe { .. } => 1,
            EffectRenderOp::HdrToneMapping { .. } => 2,
            EffectRenderOp::Choker { .. } => 2,
            EffectRenderOp::TestSignals { .. } => 1,
            EffectRenderOp::FourColorGradient { .. } => 1,
            EffectRenderOp::ColorBalance { .. } => 1,
            EffectRenderOp::Minimax { .. } => 5,
            EffectRenderOp::SpillSuppressor { .. } => 2,
            EffectRenderOp::ChannelBlur { .. } => 3,
            EffectRenderOp::LensDistortion { .. } => 4,
            EffectRenderOp::LensFlare { .. } => 4,
            EffectRenderOp::Bulge { .. } => 4,
            EffectRenderOp::Split { .. } => 3,
            EffectRenderOp::LinearColorKey { .. } => 2,
            EffectRenderOp::Extract { .. } => 1,
            EffectRenderOp::BrightnessContrast { .. } => 1,
            EffectRenderOp::Levels { .. } => 1,
            EffectRenderOp::ColorOffset { grade } => 1 + grade.source_taps(),
            EffectRenderOp::Offset { grade } => {
                if grade.may_require_filtering() {
                    4
                } else {
                    2
                }
            }
            EffectRenderOp::Twirl { .. } => 3,
            EffectRenderOp::Noise { .. } => 1,
            EffectRenderOp::Spherize { .. } => 3,
            EffectRenderOp::Magnify { grade } => grade.scaling().texel_bound(),
            EffectRenderOp::Dent { .. } => 3,
            EffectRenderOp::Warp { .. } => 3,
            EffectRenderOp::GridWarp { .. } => 3,
            EffectRenderOp::BezierWarp { .. } => 6,
            EffectRenderOp::VrConverter { .. } => 8,
            EffectRenderOp::VrRotateSphere { .. } => 5,
            EffectRenderOp::VrSphereToPlane { .. } => 5,
            EffectRenderOp::VrProject2D { .. } => 6,
            EffectRenderOp::WireRemoval { .. } => 4,
            EffectRenderOp::Median { .. } => 4,
            EffectRenderOp::SelectiveColor { .. } => 2,
            EffectRenderOp::RoughenEdges { .. } => 4,
            EffectRenderOp::EyedropperFill { .. } => 5,
            EffectRenderOp::Checkerboard { .. } => 1,
            EffectRenderOp::CellPattern { .. } => 4,
            EffectRenderOp::Fractal { grade } => {
                1 + grade.effective_iterations() / 8 + grade.oversample_side().pow(2) / 4
            }
            EffectRenderOp::Grid { .. } => 1,
            EffectRenderOp::CircleEllipse { .. } | EffectRenderOp::CircleEllipseV2 { .. } => 1,
            EffectRenderOp::ParticleSystem { .. } => 8,
            EffectRenderOp::MaskPathStroke { .. } => 8,
            // Full-frame contour tracing plus up to 250 dashed slabs; a fixed
            // planning estimate only (never a compute budget or clamp).
            EffectRenderOp::Vegas { .. } => 16,
            EffectRenderOp::Stroke { .. } => 5,
            EffectRenderOp::Fill { .. } => 1,
            EffectRenderOp::SetMatte { .. } => 2,
            EffectRenderOp::DisplacementMap { .. } => 5,
            EffectRenderOp::GrowBounds { .. } => 2,
            EffectRenderOp::Smear { .. } | EffectRenderOp::Reshape { .. } => 48,
            EffectRenderOp::DetailPreservingUpscale { .. } => 32,
            EffectRenderOp::Glass { .. } => 24,
            EffectRenderOp::VectorBlur { .. } => 32,
            EffectRenderOp::LightRays { grade } => grade.estimated_cost(),
            EffectRenderOp::CameraLensBlur { .. } | EffectRenderOp::DepthBlur { .. } => 192,
            EffectRenderOp::AdvancedLightning { grade } => grade.estimated_cost(),
            EffectRenderOp::EnvironmentMap { .. } => 16,
            EffectRenderOp::SurfaceMap { .. } => 76,
            EffectRenderOp::LightingEffects { .. } => 35,
            EffectRenderOp::Paint { grade } => grade.estimated_cost(),
            EffectRenderOp::Liquify { grade } => grade.estimated_cost(),
            EffectRenderOp::FilmDamage { grade } => 1 + u32::from(grade.has_blur()),
            EffectRenderOp::MultiIdMatte { grade, .. } => grade.estimated_cost(),
            EffectRenderOp::DataMatte { grade } => grade.estimated_cost(),
            EffectRenderOp::ChannelExtract { grade } => grade.estimated_cost(),
            EffectRenderOp::AmbientOcclusion { grade } => grade.estimated_cost(),
            EffectRenderOp::TimeDisplacement { .. } => 1,
            EffectRenderOp::WaveWorld { .. } => 22,
            EffectRenderOp::Fog3D { .. } => 16,
            EffectRenderOp::FieldDepth { grade } => grade.estimated_cost(),
            EffectRenderOp::CleanPlate { .. } => 1,
            EffectRenderOp::DeadPixelFixer { grade } => grade.estimated_cost(),
            EffectRenderOp::Caustics { grade } => grade.estimated_cost(),
            EffectRenderOp::CardDance { grade } => grade.estimated_cost(),
            EffectRenderOp::Shatter { grade } => 48 + grade.tiles().len().div_ceil(128) as u32,
            EffectRenderOp::Foam { grade } => grade.estimated_cost(),
            EffectRenderOp::PointTrails { grade } => grade.estimated_cost(),
            EffectRenderOp::MotionWarp { grade } => grade.estimated_cost(),
            EffectRenderOp::VideoCollage { .. } => 8,
            EffectRenderOp::DustScratches { .. } => 4,
            // Three passes, four when the chatter softening is enabled.
            EffectRenderOp::KeyCleaner { grade } => grade.cost(),
            EffectRenderOp::Mosaic { .. } => 2,
            EffectRenderOp::Posterize { .. } => 1,
            EffectRenderOp::MotionTile { .. } => 3,
            EffectRenderOp::Kaleidoscope { .. } => 3,
            EffectRenderOp::Bevel { .. } => 2,
            EffectRenderOp::Scatter { .. } => 3,
            EffectRenderOp::BrushStrokes { .. } => 5,
            EffectRenderOp::ColorEmboss { .. } => 4,
            EffectRenderOp::Emboss { .. } => 4,
            EffectRenderOp::HueSaturation { .. } => 2,
            EffectRenderOp::UnsharpMask { .. } => 4,
            EffectRenderOp::Lut3D { .. } | EffectRenderOp::ColorProfileConverter { .. } => 2,
            EffectRenderOp::GaussianBlur { .. } | EffectRenderOp::GaussianBlurControlled { .. } => {
                4
            }
            EffectRenderOp::Sharpen { .. } => 4,
            EffectRenderOp::ChromaticAberration { .. } => 4,
            // Planner weight only: premultiply/dispersion, both Gaussian axes
            // and the final unpremultiply/vignette write. No throughput claim.
            EffectRenderOp::PrismBlur { .. } => 5,
            EffectRenderOp::TemporalFrameBlend { .. } => 2,
            EffectRenderOp::TemporalFrameResample { .. } => 2,
            EffectRenderOp::TemporalGrain { .. } => 3,
            EffectRenderOp::MotionBlur { grade } => grade.estimated_cost(),
            EffectRenderOp::MotionDeblur { grade } => grade.estimated_cost(),
            EffectRenderOp::Deflicker { .. } => 2,
            EffectRenderOp::SimpleWireRemoval { .. } => 6,
            EffectRenderOp::SpatialGrain { .. } => 3,
            EffectRenderOp::RemoveColorMatting { .. } => 1,
            EffectRenderOp::PhotoFilter { .. } => 1,
            EffectRenderOp::JpegDamage { .. } => 1,
            EffectRenderOp::Colorama { .. } => 2,
            EffectRenderOp::ChannelCombiner { .. } => 1,
            EffectRenderOp::SmartBlur { .. } => 3,
            EffectRenderOp::Deinterlace { .. } => 1,
            EffectRenderOp::Watercolor { .. } => 2,
            EffectRenderOp::Scanlines { .. } => 1,
            EffectRenderOp::Abstraction { .. } => 3,
            EffectRenderOp::Cartoon { .. } => 3,
            EffectRenderOp::LightLeak { .. } => 1,
            EffectRenderOp::Highlight { .. } => 4,
            EffectRenderOp::ColorDifferenceKey { .. } => 1,
            EffectRenderOp::CineonConverter { .. } => 1,
            EffectRenderOp::ChromaticAdaptation { .. } => 2,
            EffectRenderOp::StarBurst { .. } => 2,
            EffectRenderOp::ColorSpaceTransform { .. } => 4,
            EffectRenderOp::OcioColorSpaceTransform { route } => 4 * route.pass_count() as u32,
            EffectRenderOp::AcesTransform { .. } => 5,
            EffectRenderOp::LightSweep { .. } => 1,
            EffectRenderOp::Beam { .. } => 2,
            EffectRenderOp::Strobe { .. } => 1,
            EffectRenderOp::RadialShadow { .. } => 4,
            EffectRenderOp::FilmLook { .. } => 3,
            EffectRenderOp::ZoomBlur { .. } => 3,
            EffectRenderOp::PageTurn { .. } => 3,
            EffectRenderOp::DifferenceMatte { .. } => 3,
            EffectRenderOp::Blend { .. } => 1,
            EffectRenderOp::CompoundArithmetic { .. } => 1,
            EffectRenderOp::Calculations { .. } => 1,
            EffectRenderOp::SetChannels { .. } => 1,
            EffectRenderOp::AnaglyphStereo { .. } => 1,
            EffectRenderOp::CompoundBlur { .. } => 5,
            EffectRenderOp::Texturize { .. } => 3,
            EffectRenderOp::PictureInPicture { .. } => 5,
            EffectRenderOp::InnerOuterKey { .. } => 4,
            EffectRenderOp::Shape { .. } => 1,
            EffectRenderOp::SolidComposite { .. } => 1,
            EffectRenderOp::BilateralBlur { .. } => 12,
            EffectRenderOp::ChromaticAberrationRemoval { .. } => 3,
            EffectRenderOp::Basic3D { .. } | EffectRenderOp::CameraView { .. } => 5,
            EffectRenderOp::BlankingFill { .. } => 8,
            EffectRenderOp::Custom { .. } => 5,
        }
    }
}

fn hash_json_value<H: std::hash::Hasher>(value: &serde_json::Value, state: &mut H) {
    use std::hash::Hash;

    match value {
        serde_json::Value::Null => {
            0u8.hash(state);
        }
        serde_json::Value::Bool(boolean) => {
            1u8.hash(state);
            boolean.hash(state);
        }
        serde_json::Value::Number(number) => {
            2u8.hash(state);
            number.to_string().hash(state);
        }
        serde_json::Value::String(text) => {
            3u8.hash(state);
            text.hash(state);
        }
        serde_json::Value::Array(items) => {
            4u8.hash(state);
            items.len().hash(state);
            for item in items {
                hash_json_value(item, state);
            }
        }
        serde_json::Value::Object(map) => {
            5u8.hash(state);
            let mut entries = map.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(key, _)| *key);
            entries.len().hash(state);
            for (key, value) in entries {
                key.hash(state);
                hash_json_value(value, state);
            }
        }
    }
}

#[path = "image_input_preparation.rs"]
mod image_input_preparation;
pub use image_input_preparation::{
    EffectImageInputDeclaration, EffectImageInputFactoryPreparer, EffectImageInputNominalRange,
    EffectImageInputPort, EffectImageInputRenderParamsBuilder, PreparedEffectImageInputs,
};

#[derive(Clone)]
enum EffectEvaluatorFactory {
    Frame {
        build: EffectGraphBuilder,
        complete_image_processor: bool,
    },
    Prepared(EffectGraphPreparer),
    /// Owned by the title source, before the pixel graph is built.
    VectorGeometry,
    ImageInputs(Arc<image_input_preparation::ImageInputFactory>),
    Transition(transition_definition::TransitionFactory),
}

/// A momentary command declared by an effect on its user interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectButtonDescription {
    /// Stable command name within this effect definition.
    pub name: String,
    /// User-visible caption.
    pub label: String,
    /// Whether the definition enables the command.
    pub enabled: bool,
}

/// One row in a definition-owned, depth-first Inspector layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectInspectorEntry {
    pub depth: usize,
    pub item: EffectInspectorItem,
}

/// Layout references the original author controls and carries no parameter values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectInspectorItem {
    Group(EffectInspectorGroup),
    Parameter(ParameterId),
    Button(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectInspectorGroup {
    pub id: String,
    pub label: String,
    pub initially_open: bool,
    pub secret: bool,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct EffectDefinition {
    key: String,
    display_name: String,
    category_path: Vec<String>,
    default_properties: PropertyBag,
    buttons: Vec<EffectButtonDescription>,
    inspector_layout: Option<Arc<[EffectInspectorEntry]>>,
    timeline_marker_parameters: Vec<(String, bool)>,
    project_property_initializer: Option<crate::EffectProjectPropertyInitializer>,
    project_property_initializer_retained_bytes: usize,
    evaluator_factory: Option<EffectEvaluatorFactory>,
    execution_contract: EffectExecutionContract,
    extension_contract: Option<EffectExtensionContract>,
    color_domain_contract: EffectColorDomainContract,
    definition_registry_revision: u64,
}

/// Invalid effect definition rejected before it can enter the registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectDefinitionError {
    /// Effect keys are persistent machine identities and cannot be empty.
    #[error("effect definition key cannot be empty")]
    EmptyKey,
    /// A malformed parameter contract cannot enter the global registry.
    #[error("effect `{effect_key}` parameter `{parameter_id}` has invalid schema: {reason}")]
    InvalidParameterSchema {
        effect_key: String,
        parameter_id: ParameterId,
        reason: String,
    },
    /// A definition cannot resolve one stable parameter ID to two addresses.
    #[error(
        "effect `{effect_key}` parameter `{parameter_id}` is duplicated at `{first_address}` and `{second_address}`"
    )]
    DuplicateParameterId {
        effect_key: String,
        parameter_id: ParameterId,
        first_address: String,
        second_address: String,
    },
    /// Ruler markers must refer to a unique scalar frame parameter.
    #[error("effect `{effect_key}` has an invalid ruler marker parameter `{path}`")]
    InvalidTimelineMarkerParameter { effect_key: String, path: String },
    /// The typed execution contract is internally inconsistent.
    #[error("effect `{effect_key}` has an invalid execution contract: {reason}")]
    InvalidExecutionContract { effect_key: String, reason: String },
    /// Process-local registry generation can no longer advance safely.
    #[error("effect definition registry revision exhausted")]
    RegistryRevisionExhausted,
    /// A contextual definition cannot materialize schemas without its owner.
    #[error("effect `{effect_key}` requires owner project geometry")]
    ProjectGeometryRequired { effect_key: String },
    /// A project-dependent template did not produce a valid concrete schema.
    #[error("effect `{effect_key}` project properties are invalid: {reason}")]
    InvalidProjectProperties { effect_key: String, reason: String },
}

/// Failure to instantiate one author-visible Effect from the live registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectInstantiationError {
    /// The persistent definition identity is not currently registered.
    #[error("effect definition is not registered: {effect_key}")]
    DefinitionUnavailable { effect_key: String },
    /// The definition exists but cannot currently provide visual execution.
    #[error("effect definition is not currently authorable: {effect_key}")]
    DefinitionNotAuthorable { effect_key: String },
    #[error(transparent)]
    Properties(#[from] EffectDefinitionError),
}

impl EffectDefinition {
    /// Create an effect definition with an explicit processing-domain contract.
    ///
    /// Callers must select the domain intentionally; definitions never infer a
    /// display, log, data, or mask contract from the render operation.
    pub fn new(
        key: impl Into<String>,
        display_name: impl Into<String>,
        default_properties: PropertyBag,
        color_domain_contract: EffectColorDomainContract,
    ) -> Self {
        Self {
            key: key.into(),
            display_name: display_name.into(),
            category_path: Vec::new(),
            default_properties,
            buttons: Vec::new(),
            inspector_layout: None,
            timeline_marker_parameters: Vec::new(),
            project_property_initializer: None,
            project_property_initializer_retained_bytes: 0,
            evaluator_factory: None,
            execution_contract: EffectExecutionContract::default(),
            extension_contract: None,
            color_domain_contract,
            definition_registry_revision: 0,
        }
    }

    pub fn with_category(mut self, category_path: Vec<String>) -> Self {
        self.category_path = category_path;
        self
    }

    pub fn with_property(mut self, descriptor: PropertyDescriptor) -> Self {
        self.default_properties.define(descriptor);
        self
    }

    pub fn with_properties(mut self, properties: PropertyBag) -> Self {
        for (_, property) in properties.iter() {
            self.default_properties.upsert(property.clone());
        }
        self
    }

    /// Add contextual properties before author instantiation and exact schema
    /// admission. Literal base properties must remain unchanged. The byte charge
    /// covers immutable data captured by the initializer, excluding its Arc.
    pub fn with_project_properties(
        mut self,
        initializer: crate::EffectProjectPropertyInitializer,
        retained_bytes: usize,
    ) -> Self {
        self.project_property_initializer = Some(initializer);
        self.project_property_initializer_retained_bytes = retained_bytes;
        self
    }

    pub(crate) fn resolved_properties(
        &self,
        geometry: Option<EffectProjectGeometry>,
    ) -> Result<std::borrow::Cow<'_, PropertyBag>, EffectDefinitionError> {
        let Some(initializer) = &self.project_property_initializer else {
            return Ok(std::borrow::Cow::Borrowed(&self.default_properties));
        };
        let geometry = geometry.ok_or_else(|| EffectDefinitionError::ProjectGeometryRequired {
            effect_key: self.key.clone(),
        })?;
        let invalid = |reason: String| EffectDefinitionError::InvalidProjectProperties {
            effect_key: self.key.clone(),
            reason,
        };
        let mut properties = self.default_properties.clone();
        catch_unwind(AssertUnwindSafe(|| initializer(geometry, &mut properties)))
            .map_err(|_| invalid("initializer panicked".into()))??;
        for (path, property) in self.default_properties.iter() {
            if properties.property(path) != Some(property) {
                return Err(invalid(format!(
                    "initializer changed literal property `{path}`"
                )));
            }
        }
        self.validate_properties(&properties)?;
        Ok(std::borrow::Cow::Owned(properties))
    }

    /// Materialize defaults and their project binding with fresh author identities.
    /// The caller still selects and admits the appropriate author family.
    pub fn instantiate_author_state(
        &self,
        geometry: Option<EffectProjectGeometry>,
    ) -> Result<(PropertyBag, serde_json::Value), EffectDefinitionError> {
        let mut properties = self.resolved_properties(geometry)?.into_owned();
        properties.fork_author_identities();
        let params = if self.project_property_initializer.is_some() {
            crate::project_properties::encode_binding(geometry.ok_or_else(|| {
                EffectDefinitionError::ProjectGeometryRequired { effect_key: self.key.clone() }
            })?)
            .map_err(|reason| EffectDefinitionError::InvalidProjectProperties {
                effect_key: self.key.clone(),
                reason,
            })?
        } else {
            serde_json::json!({})
        };
        Ok((properties, params))
    }

    pub(crate) fn project_geometry_for_instance(
        &self,
        params: &serde_json::Value,
        current: Option<EffectProjectGeometry>,
    ) -> Result<Option<EffectProjectGeometry>, String> {
        if self.project_property_initializer.is_none() {
            if crate::project_properties::has_binding(params) {
                return Err("definition no longer declares project-dependent defaults".into());
            }
            return Ok(None);
        }
        let bound = crate::project_properties::decode_binding(params)?;
        if current != Some(bound) {
            return Err("effect defaults require the original owner project geometry".into());
        }
        Ok(Some(bound))
    }

    pub fn with_graph_builder(mut self, graph_builder: EffectGraphBuilder) -> Self {
        self.evaluator_factory = Some(EffectEvaluatorFactory::Frame {
            build: graph_builder,
            complete_image_processor: false,
        });
        self.execution_contract.topology = EffectGraphTopology::LinearChain;
        self
    }

    pub fn with_branching_graph_builder(mut self, graph_builder: EffectGraphBuilder) -> Self {
        self.evaluator_factory = Some(EffectEvaluatorFactory::Frame {
            build: graph_builder,
            complete_image_processor: false,
        });
        self.execution_contract.topology = EffectGraphTopology::GeneralDag;
        self
    }

    /// Bind a preparation function that resolves immutable resources once.
    pub fn with_prepared_graph_builder(mut self, graph_preparer: EffectGraphPreparer) -> Self {
        self.evaluator_factory = Some(EffectEvaluatorFactory::Prepared(graph_preparer));
        self
    }

    /// Declare the complete typed execution contract.
    pub fn with_execution_contract(mut self, execution_contract: EffectExecutionContract) -> Self {
        self.execution_contract = execution_contract;
        self
    }

    pub fn with_custom_render_processor(
        self,
        params_builder: EffectRenderParamsBuilder,
        processor: CustomEffectRenderProcessor,
    ) -> Self {
        self.with_custom_render_backend(
            params_builder,
            None,
            EffectCachePolicy::Deterministic,
            processor,
        )
    }

    pub fn with_custom_render_backend(
        self,
        params_builder: EffectRenderParamsBuilder,
        cache_key_builder: Option<EffectCacheKeyBuilder>,
        cache_policy: EffectCachePolicy,
        processor: CustomEffectRenderProcessor,
    ) -> Self {
        self.with_custom_processor_binding(
            params_builder,
            cache_key_builder,
            cache_policy,
            CustomEffectProcessorBinding::new(processor),
        )
    }

    /// Bind a Float32 processor to the same compiled graph used by preview and export.
    pub fn with_custom_float_render_backend(
        self,
        params_builder: EffectRenderParamsBuilder,
        cache_key_builder: Option<EffectCacheKeyBuilder>,
        cache_policy: EffectCachePolicy,
        processor: CustomEffectFloatRenderProcessor,
    ) -> Self {
        self.with_custom_processor_binding(
            params_builder,
            cache_key_builder,
            cache_policy,
            CustomEffectProcessorBinding::new_f32(processor),
        )
    }

    /// Bind execution-owned reusable Float32 instances. The factory is
    /// immutable; its instances never belong to the global definition registry.
    pub fn with_custom_float_processor_factory(
        self,
        params_builder: EffectRenderParamsBuilder,
        cache_key_builder: Option<EffectCacheKeyBuilder>,
        cache_policy: EffectCachePolicy,
        factory: Arc<dyn crate::EffectFloatProcessorFactory>,
    ) -> Self {
        self.with_custom_processor_binding(
            params_builder,
            cache_key_builder,
            cache_policy,
            CustomEffectProcessorBinding {
                revision: NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
                alpha_contract: factory.alpha_contract(),
                input_role: factory.input_role(),
                image_scale_requirement: factory.image_scale_requirement(),
                requires_input_service: factory.requires_input_service(),
                supports_image_layout: factory.supports_image_layout(),
                supports_image_output: factory.supports_image_output(),
                supports_interactive_preview: factory.supports_interactive_preview(),
                permits_independent_cpu_owners: factory.permits_independent_cpu_owners(),
                processor: CustomEffectProcessor::Float32Factory(factory),
                runtime_owner: None,
                occurrence_id: None,
                named_inputs: None,
                project_geometry: None,
                binary_parameters: None,
            },
        )
    }

    fn with_custom_processor_binding(
        mut self,
        params_builder: EffectRenderParamsBuilder,
        cache_key_builder: Option<EffectCacheKeyBuilder>,
        cache_policy: EffectCachePolicy,
        processor: CustomEffectProcessorBinding,
    ) -> Self {
        let effect_key = self.key.clone();
        let role = processor.input_role();
        let complete_image_processor = processor.supports_image_output()
            && !matches!(role, crate::EffectFloatProcessorInputRole::NamedImages(_));
        let build: EffectGraphBuilder = Arc::new(move |effect, context, graph| {
            if matches!(role, crate::EffectFloatProcessorInputRole::NamedImages(_)) {
                return Err(EffectGraphBuildError::InvalidExecutionContract {
                        reason: "named image processors require their compiled host layout, not a Clip effect graph".into(),
                    });
            }
            if let Some(params) = params_builder(effect, context)? {
                let cache_key =
                    cache_key_builder.as_ref().and_then(|builder| builder(effect, context));
                let op = EffectRenderOp::Custom {
                    key: effect_key.clone(),
                    params,
                    cache_key,
                    cache_policy,
                    processor: Some(processor.clone()),
                };
                match role {
                    crate::EffectFloatProcessorInputRole::SingleImage => {
                        graph.append_unary(op);
                    }
                    crate::EffectFloatProcessorInputRole::NoImage => {
                        graph.append_custom_source(op);
                    }
                    crate::EffectFloatProcessorInputRole::NamedImages(_) => {
                        return Err(EffectGraphBuildError::InvalidExecutionContract {
                                reason: "named image processors require their compiled host layout, not a Clip effect graph".into(),
                            });
                    }
                }
            }
            Ok(())
        });
        self.evaluator_factory =
            Some(EffectEvaluatorFactory::Frame { build, complete_image_processor });
        self.execution_contract.topology = match role {
            crate::EffectFloatProcessorInputRole::SingleImage => EffectGraphTopology::LinearChain,
            crate::EffectFloatProcessorInputRole::NoImage => EffectGraphTopology::GeneralDag,
            crate::EffectFloatProcessorInputRole::NamedImages(_) => EffectGraphTopology::GeneralDag,
        };
        self
    }

    /// Display commands available from this definition's native owner.
    pub fn with_buttons(mut self, buttons: Vec<EffectButtonDescription>) -> Self {
        self.buttons = buttons;
        self
    }

    /// Button captions and identities in declaration order.
    pub fn buttons(&self) -> &[EffectButtonDescription] {
        &self.buttons
    }

    /// Attach validated presentation order for the definition's existing controls.
    pub fn with_inspector_layout(mut self, entries: Vec<EffectInspectorEntry>) -> Self {
        self.inspector_layout = (!entries.is_empty()).then(|| entries.into());
        self
    }

    pub fn inspector_layout(&self) -> Option<&Arc<[EffectInspectorEntry]>> {
        self.inspector_layout.as_ref()
    }

    /// Mark existing scalar frame parameters by canonical property path and
    /// their initial visibility. Frame values are relative to the effect origin.
    pub fn with_timeline_marker_parameters(mut self, parameters: Vec<(String, bool)>) -> Self {
        self.timeline_marker_parameters = parameters;
        self
    }

    pub fn timeline_marker_parameters(&self) -> &[(String, bool)] {
        &self.timeline_marker_parameters
    }

    /// Bind the Effect Extension version and availability contract.
    pub fn with_extension_contract(mut self, extension_contract: EffectExtensionContract) -> Self {
        self.extension_contract = Some(extension_contract);
        self
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn category_path(&self) -> &[String] {
        &self.category_path
    }

    #[cfg(test)]
    pub(crate) fn default_properties(&self) -> &PropertyBag {
        &self.default_properties
    }

    pub(crate) fn has_evaluator(&self) -> bool {
        matches!(
            self.evaluator_factory,
            Some(
                EffectEvaluatorFactory::Frame { .. }
                    | EffectEvaluatorFactory::Prepared(_)
                    | EffectEvaluatorFactory::VectorGeometry
                    | EffectEvaluatorFactory::ImageInputs(_)
            )
        )
    }

    /// Complete execution contract owned by this definition.
    pub fn execution_contract(&self) -> EffectExecutionContract {
        self.execution_contract
    }

    /// Exact input/output processing domain declared by this definition.
    pub fn color_domain_contract(&self) -> EffectColorDomainContract {
        self.color_domain_contract
    }

    pub fn supports_visual_evaluation(&self) -> bool {
        self.has_evaluator() && self.has_visible_execution_contract()
    }

    fn has_visible_execution_contract(&self) -> bool {
        let contract = self.execution_contract;
        let ordered_image = matches!(
            self.evaluator_factory,
            Some(
                EffectEvaluatorFactory::Frame { complete_image_processor: true, .. }
                    | EffectEvaluatorFactory::ImageInputs(_)
            )
        ) && contract.execution_modes.contains(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::Float32,
        ) && contract.temporal_input
            == crate::EffectTemporalInputExtent::CURRENT_FRAME;
        !contract.execution_modes.is_empty()
            && (contract.state_model == crate::EffectStateModel::Stateless || ordered_image)
            && effect_extension_is_library_visible(
                self.key(),
                self.definition_registry_revision,
                self.extension_contract(),
            )
    }

    /// Contract bound to this registered effect definition, if any.
    pub fn extension_contract(&self) -> Option<&EffectExtensionContract> {
        self.extension_contract.as_ref()
    }

    pub(crate) const fn definition_registry_revision(&self) -> u64 {
        self.definition_registry_revision
    }

    pub(crate) const fn is_registered_builtin(&self) -> bool {
        self.definition_registry_revision == BUILTIN_EFFECT_DEFINITION_REVISION
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        let category_bytes = self
            .category_path
            .iter()
            .map(String::capacity)
            .fold(0_usize, usize::saturating_add);
        let mut author = mondrian_core::AuthoringFootprintCollector::new();
        let property_bytes = author.collect(&self.default_properties).map_or(usize::MAX, |()| {
            usize::try_from(author.finish().total_bytes()).unwrap_or(usize::MAX)
        });
        let extension_bytes = self
            .extension_contract
            .as_ref()
            .map_or(0, |contract| contract.extension_version.capacity());
        std::mem::size_of::<Self>()
            .saturating_add(self.key.capacity())
            .saturating_add(self.display_name.capacity())
            .saturating_add(
                self.category_path.capacity().saturating_mul(std::mem::size_of::<String>()),
            )
            .saturating_add(category_bytes)
            .saturating_add(property_bytes)
            .saturating_add(
                self.buttons.iter().fold(
                    self.buttons
                        .capacity()
                        .saturating_mul(std::mem::size_of::<EffectButtonDescription>()),
                    |bytes, button| {
                        bytes
                            .saturating_add(button.name.capacity())
                            .saturating_add(button.label.capacity())
                    },
                ),
            )
            .saturating_add(self.inspector_layout.as_ref().map_or(0, |layout| {
                layout.iter().fold(
                    layout.len().saturating_mul(std::mem::size_of::<EffectInspectorEntry>()),
                    |bytes, row| {
                        let text = match &row.item {
                            EffectInspectorItem::Group(group) => {
                                group.id.capacity().saturating_add(group.label.capacity())
                            }
                            EffectInspectorItem::Parameter(id) => id.storage_owner().capacity(),
                            EffectInspectorItem::Button(name) => name.capacity(),
                        };
                        bytes.saturating_add(text)
                    },
                )
            }))
            .saturating_add(self.project_property_initializer_retained_bytes)
            .saturating_add(if self.project_property_initializer.is_some() {
                OPAQUE_EFFECT_EVALUATOR_BASE_CHARGE_BYTES
            } else {
                0
            })
            .saturating_add(extension_bytes)
            .saturating_add(OPAQUE_EFFECT_EVALUATOR_BASE_CHARGE_BYTES)
            .saturating_add(match &self.evaluator_factory {
                Some(EffectEvaluatorFactory::Transition(factory)) => {
                    factory.retained_resource_bytes
                }
                Some(EffectEvaluatorFactory::ImageInputs(factory)) => factory.retained_bytes,
                _ => 0,
            })
    }

    /// Validate stable schema identity before registry publication.
    pub fn validate(&self) -> Result<(), EffectDefinitionError> {
        if self.key.trim().is_empty() {
            return Err(EffectDefinitionError::EmptyKey);
        }
        self.execution_contract.validate().map_err(|error| {
            EffectDefinitionError::InvalidExecutionContract {
                effect_key: self.key.clone(),
                reason: error.to_string(),
            }
        })?;
        self.validate_properties(&self.default_properties)?;
        let mut marker_paths = std::collections::BTreeSet::new();
        for (path, _) in &self.timeline_marker_parameters {
            if !marker_paths.insert(path)
                || !self.default_properties.property(path).is_some_and(|property| {
                    property.descriptor.schema.unit == ParameterUnit::Frames
                        && matches!(property.static_value(), PropertyValue::Double(_))
                })
            {
                return Err(EffectDefinitionError::InvalidTimelineMarkerParameter {
                    effect_key: self.key.clone(),
                    path: path.clone(),
                });
            }
        }
        self.validate_transition_factory()
    }

    fn validate_properties(&self, properties: &PropertyBag) -> Result<(), EffectDefinitionError> {
        let mut parameter_addresses = HashMap::<ParameterId, String>::new();
        for (address, property) in properties.iter() {
            let schema = &property.descriptor.schema;
            property
                .validate()
                .map_err(|error| EffectDefinitionError::InvalidParameterSchema {
                    effect_key: self.key.clone(),
                    parameter_id: schema.parameter_id.clone(),
                    reason: error.to_string(),
                })?;
            if let Some(first_address) =
                parameter_addresses.insert(schema.parameter_id.clone(), address.to_string())
            {
                return Err(EffectDefinitionError::DuplicateParameterId {
                    effect_key: self.key.clone(),
                    parameter_id: schema.parameter_id.clone(),
                    first_address,
                    second_address: address.to_string(),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn prepare_evaluator(
        &self,
        effect: &EffectNode,
        working_color_space: WorkingColorSpace,
        resources: EffectPreparationContext<'_>,
    ) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
        let factory = self.evaluator_factory.as_ref().ok_or_else(|| {
            EffectGraphBuildError::EvaluationUnsupported {
                effect_key: self.key.clone(),
                effect_id: effect.id,
            }
        })?;
        if resources.image_inputs().iter().any(|input| input.effect_id() == effect.id)
            && !matches!(factory, EffectEvaluatorFactory::ImageInputs(_))
        {
            return Err(EffectGraphBuildError::InvalidAuthorState {
                effect_key: self.key.clone(),
                effect_id: effect.id,
                reason: "definition does not consume the supplied image input layout".into(),
            });
        }
        if self.execution_contract.resource_lifetime == EffectResourceLifetime::PreparedProgram
            && matches!(factory, EffectEvaluatorFactory::Frame { .. })
        {
            return Err(EffectGraphBuildError::ResourcePreparationUnsupported {
                effect_key: self.key.clone(),
                effect_id: effect.id,
            });
        }
        match factory {
            EffectEvaluatorFactory::VectorGeometry => {
                Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: self.key.clone(),
                    effect_id: effect.id,
                    reason: "Vector Motion requires title geometry before the first raster effect"
                        .into(),
                })
            }
            EffectEvaluatorFactory::Transition(_) => {
                Err(EffectGraphBuildError::EvaluationUnsupported {
                    effect_key: self.key.clone(),
                    effect_id: effect.id,
                })
            }
            EffectEvaluatorFactory::Frame { build, .. } => {
                Ok(PreparedEffectEvaluator::new(Arc::clone(build)))
            }
            EffectEvaluatorFactory::ImageInputs(factory) => {
                image_input_preparation::prepare_evaluator(self, factory, effect, resources)
            }
            EffectEvaluatorFactory::Prepared(preparer) => {
                match catch_unwind(AssertUnwindSafe(|| {
                    preparer(effect, working_color_space, resources)
                })) {
                    Ok(result) => result,
                    Err(_) => {
                        record_extension_runtime_failure(
                            self.key(),
                            self.definition_registry_revision,
                            self.extension_contract(),
                            "effect resource preparer panicked",
                        );
                        Err(EffectGraphBuildError::BuilderPanicked {
                            effect_key: self.key.clone(),
                            effect_id: effect.id,
                        })
                    }
                }
            }
        }
    }
}

const BUILTIN_EFFECT_DEFINITION_REVISION: u64 = 1;

/// Global effect definition registry. Entries are retained until process exit;
/// replacing a definition advances its registry revision. This registry does
/// not implement the future Extension installation or unload lifecycle.
fn effect_registry() -> &'static RwLock<HashMap<String, Arc<EffectDefinition>>> {
    static REGISTRY: OnceLock<RwLock<HashMap<String, Arc<EffectDefinition>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut definitions = HashMap::new();
        for effect_type in EffectType::BUILTINS {
            let mut definition = builtin_effect_definition(effect_type.clone());
            definition.definition_registry_revision = BUILTIN_EFFECT_DEFINITION_REVISION;
            definition
                .validate()
                .unwrap_or_else(|error| panic!("invalid built-in effect definition: {error}"));
            definitions.insert(definition.key.clone(), Arc::new(definition));
        }
        RwLock::new(definitions)
    })
}

fn effect_registry_revision_counter() -> &'static AtomicU64 {
    static REVISION: AtomicU64 = AtomicU64::new(BUILTIN_EFFECT_DEFINITION_REVISION);
    &REVISION
}

/// Process-local revision of the effect definition registry.
///
/// Prepared-program cache identity includes this value so replacing any effect
/// definition conservatively invalidates previously bound code and resources.
pub fn effect_registry_revision() -> u64 {
    effect_registry_revision_counter().load(Ordering::Acquire)
}

pub fn register_effect_definition(
    definition: EffectDefinition,
) -> Result<(), EffectDefinitionError> {
    publish_effect_definition(definition, true).map(|_| ())
}

/// Discover an installed definition without replacing an existing owner of
/// the same key or advancing its registry revision.
pub fn register_effect_definition_if_absent(
    definition: EffectDefinition,
) -> Result<bool, EffectDefinitionError> {
    publish_effect_definition(definition, false)
}

fn publish_effect_definition(
    mut definition: EffectDefinition,
    replace_existing: bool,
) -> Result<bool, EffectDefinitionError> {
    definition.validate()?;
    let key = definition.key.clone();
    let mut registry = effect_registry().write().unwrap_or_else(|e| e.into_inner());
    if !replace_existing && registry.contains_key(&key) {
        return Ok(false);
    }
    let previous_revision = effect_registry_revision_counter()
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |revision| {
            revision.checked_add(1)
        })
        .map_err(|_| EffectDefinitionError::RegistryRevisionExhausted)?;
    definition.definition_registry_revision = previous_revision + 1;
    if let Some(EffectEvaluatorFactory::Transition(factory)) = &mut definition.evaluator_factory {
        factory.revision = NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel);
    }
    registry.insert(key, Arc::new(definition));
    Ok(true)
}

pub fn effect_definition(effect_type: &EffectType) -> Option<Arc<EffectDefinition>> {
    effect_definition_by_key(effect_type.as_key())
}

/// Resolve the original definition without assigning a Clip EffectType family.
pub fn effect_definition_by_key(key: &str) -> Option<Arc<EffectDefinition>> {
    effect_registry().read().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
}

/// Instantiate one Effect author node from the current registered definition.
///
/// Production authoring must use this fallible constructor. It captures the
/// definition's validated Parameter Schema defaults and fails closed when a
/// stale browser action names a missing or currently unavailable definition;
/// it never authors an empty-property placeholder that could later render with
/// different semantics.
pub fn instantiate_effect_node(
    effect_type: EffectType,
) -> Result<EffectNode, EffectInstantiationError> {
    instantiate_effect_node_in_project(effect_type, None)
}

/// Instantiate concrete defaults against the immutable owner project window.
/// Literal definitions keep their original schema and do not capture a binding.
pub fn instantiate_effect_node_with_project_geometry(
    effect_type: EffectType,
    project_geometry: EffectProjectGeometry,
) -> Result<EffectNode, EffectInstantiationError> {
    instantiate_effect_node_in_project(effect_type, Some(project_geometry))
}

fn instantiate_effect_node_in_project(
    effect_type: EffectType,
    project_geometry: Option<EffectProjectGeometry>,
) -> Result<EffectNode, EffectInstantiationError> {
    let effect_key = effect_type.key();
    let definition = effect_definition(&effect_type).ok_or_else(|| {
        EffectInstantiationError::DefinitionUnavailable { effect_key: effect_key.clone() }
    })?;
    if !definition.supports_visual_evaluation() {
        return Err(EffectInstantiationError::DefinitionNotAuthorable { effect_key });
    }
    let (properties, params) = definition.instantiate_author_state(project_geometry)?;
    let mut node = EffectNode {
        id: EffectId::new(),
        effect_type,
        properties,
        params,
        is_enabled: true,
    };
    authoring::initialize_instance(&mut node, project_geometry)?;
    Ok(node)
}

pub fn effect_library_types() -> Vec<EffectType> {
    let registry = effect_registry().read().unwrap_or_else(|e| e.into_inner());
    let mut effects = registry
        .values()
        .filter(|definition| definition.supports_visual_evaluation())
        .map(|definition| EffectType::from_key(definition.key()))
        .collect::<Vec<_>>();
    effects.sort_by(|a, b| a.display_name().cmp(b.display_name()));
    effects
}

/// A node in the effect category tree.
#[derive(Debug, Clone)]
pub struct EffectCategoryNode {
    pub name: String,
    pub children: Vec<EffectCategoryNode>,
    pub effects: Vec<EffectType>,
}

/// Build a hierarchical category tree from all registered effects.
pub fn effect_category_tree() -> Vec<EffectCategoryNode> {
    let registry = effect_registry().read().unwrap_or_else(|e| e.into_inner());
    let mut roots: Vec<EffectCategoryNode> = Vec::new();

    for definition in registry.values() {
        if !definition.supports_visual_evaluation() {
            continue;
        }
        let effect_type = EffectType::from_key(definition.key());
        let path = definition.category_path();

        if path.is_empty() {
            // No category: add to a default "其他" root
            insert_effect_into_tree(&mut roots, &["其他".to_string()], &effect_type);
        } else {
            insert_effect_into_tree(&mut roots, path, &effect_type);
        }
    }

    // Sort each level alphabetically
    sort_category_tree(&mut roots);
    roots
}

fn insert_effect_into_tree(
    nodes: &mut Vec<EffectCategoryNode>,
    path: &[String],
    effect_type: &EffectType,
) {
    if path.is_empty() {
        return;
    }
    let head = &path[0];
    let tail = &path[1..];

    let node = nodes.iter_mut().find(|n| n.name == *head);
    if tail.is_empty() {
        // Leaf: add effect to this category
        if let Some(node) = node {
            node.effects.push(effect_type.clone());
        } else {
            nodes.push(EffectCategoryNode {
                name: head.clone(),
                children: Vec::new(),
                effects: vec![effect_type.clone()],
            });
        }
    } else if let Some(node) = node {
        insert_effect_into_tree(&mut node.children, tail, effect_type);
    } else {
        let mut new_node = EffectCategoryNode {
            name: head.clone(),
            children: Vec::new(),
            effects: Vec::new(),
        };
        insert_effect_into_tree(&mut new_node.children, tail, effect_type);
        nodes.push(new_node);
    }
}

fn sort_category_tree(nodes: &mut [EffectCategoryNode]) {
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    for node in nodes.iter_mut() {
        node.effects.sort_by(|a, b| a.display_name().cmp(b.display_name()));
        sort_category_tree(&mut node.children);
    }
}

/// Evaluate enabled authored effects into one render graph.
///
/// Disabled effects are explicit identity operations. Every enabled effect
/// must have an available evaluator and all required resources.
pub fn build_effect_render_graph(
    effects: &[EffectNode],
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<EffectRenderGraph, EffectGraphBuildError> {
    crate::PreparedEffectStack::prepare(effects, working_color_space)?.evaluate_graph(time)
}

/// Build, mask-inject, and compile the effect graph for a clip.
///
/// This is the entry point used by the render plan builder. It replaces the
/// former `Clip::evaluate_compiled_effect_graph()` method, which lived in
/// `mondrian-timeline` and constituted an architecture violation (P-ARCH1).
pub fn compile_clip_effect_graph(
    effects: &[EffectNode],
    masks: &[MaskComponent],
    time: TimelineTime,
    working_color_space: WorkingColorSpace,
) -> Result<Arc<CompiledEffectGraph>, EffectGraphBuildError> {
    crate::PreparedEffectProgram::prepare(effects, masks, working_color_space)?.evaluate(time)
}

/// Extension trait for EffectNode methods that require the effect registry.
pub trait EffectNodeExt {
    /// Construct an author instance from the currently registered
    /// definition's canonical parameter defaults.
    fn with_defaults(effect_type: EffectType) -> Self;
}

impl EffectNodeExt for EffectNode {
    fn with_defaults(effect_type: EffectType) -> Self {
        let mut default_properties = effect_definition(&effect_type)
            .map(|definition| {
                assert!(
                    definition.project_property_initializer.is_none(),
                    "contextual definitions require instantiate_effect_node_with_project_geometry"
                );
                definition.default_properties.clone()
            })
            .unwrap_or_default();
        default_properties.fork_author_identities();
        Self {
            id: EffectId::new(),
            properties: default_properties,
            effect_type,
            params: serde_json::json!({}),
            is_enabled: true,
        }
    }
}

// PropertyHost impl for EffectNode moved to mondrian_core::effect_data

fn default_properties_for(effect_type: EffectType) -> PropertyBag {
    authoring::properties(&effect_type)
}

fn define_particle_properties(properties: &mut PropertyBag, kind: &EffectType) {
    use crate::particle_system::{
        PARTICLE_BLEND_OPTIONS, PARTICLE_GROUP, PARTICLE_SCALARS, PARTICLE_SHAPE_OPTIONS,
    };
    define_builtin_property(
        properties,
        kind,
        "emitter_position",
        PARTICLE_GROUP,
        "发射器位置",
        PropertyValue::Vec2(glam::Vec2::splat(0.5)),
        None,
        None,
        None,
    );
    for (key, label, options) in [
        ("emitter_shape", "发射形状", PARTICLE_SHAPE_OPTIONS),
        ("blend", "混合方式", PARTICLE_BLEND_OPTIONS),
    ] {
        define_builtin_enum_property(
            properties,
            kind,
            key,
            PARTICLE_GROUP,
            label,
            options[0].0,
            options
                .iter()
                .map(|&(option, label)| {
                    ParameterEnumOption::new(
                        option,
                        label,
                        format!("mondrian.effect.particle_system.{key}.{option}"),
                    )
                })
                .collect(),
        );
    }
    let defaults = crate::particle_system::ParticleEmitter::default();
    for scalar in PARTICLE_SCALARS {
        define_builtin_property(
            properties,
            kind,
            scalar.key,
            PARTICLE_GROUP,
            scalar.label,
            PropertyValue::Float((scalar.read)(&defaults) * scalar.scale),
            Some(f64::from(scalar.bounds[0])),
            Some(f64::from(scalar.bounds[1])),
            Some(scalar.step),
        );
    }
    define_builtin_property(
        properties,
        kind,
        "color",
        PARTICLE_GROUP,
        "粒子颜色",
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
        None,
        None,
        None,
    );
    define_builtin_property(
        properties,
        kind,
        "seed",
        PARTICLE_GROUP,
        "随机种子",
        PropertyValue::Int(0),
        Some(0.0),
        Some(9999.0),
        Some(1.0),
    );
}

fn define_blanking_fill_properties(properties: &mut PropertyBag, kind: &EffectType) {
    const SOURCE: &str = "遮幅填充源";
    const EXTENT: &str = "填充范围";
    const LOOK: &str = "填充外观";
    const SHADOW: &str = "下拉阴影";
    const STRETCH: &str = "边缘拉伸";
    let defaults = crate::BlankingFillParameters::default();
    let edge = crate::BLANKING_FILL_MAX_EDGE;
    for (key, label, value, range) in [
        (
            "source_zoom",
            "缩放",
            PropertyValue::Float(defaults.source_zoom),
            Some(crate::BLANKING_FILL_SOURCE_ZOOM_RANGE),
        ),
        (
            "split_lr",
            "左右拆分",
            PropertyValue::Bool(defaults.crop_split[0]),
            None,
        ),
        (
            "crop_left",
            "裁切左侧",
            PropertyValue::Float(defaults.crop[0]),
            Some([0.0, edge]),
        ),
        (
            "crop_right",
            "裁切右侧",
            PropertyValue::Float(defaults.crop[2]),
            Some([0.0, edge]),
        ),
        (
            "split_tb",
            "上下拆分",
            PropertyValue::Bool(defaults.crop_split[1]),
            None,
        ),
        (
            "crop_top",
            "裁切顶部",
            PropertyValue::Float(defaults.crop[1]),
            Some([0.0, edge]),
        ),
        (
            "crop_bottom",
            "裁切底部",
            PropertyValue::Float(defaults.crop[3]),
            Some([0.0, edge]),
        ),
        ("center", "居中", PropertyValue::Bool(defaults.center), None),
    ] {
        define_builtin_property(
            properties,
            kind,
            key,
            SOURCE,
            label,
            value,
            range.map(|[min, _]| f64::from(min)),
            range.map(|[_, max]| f64::from(max)),
            range.map(|_| 0.01),
        );
    }
    define_builtin_enum_property(
        properties,
        kind,
        "zoom_mode",
        EXTENT,
        "缩放模式",
        defaults.mode.key(),
        crate::BlankingFillMode::ALL
            .into_iter()
            .zip(["拉伸至画面", "缩放至画面", "手动", "拉伸前景边缘", "镜像"])
            .map(|(mode, label)| {
                let key = mode.key();
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.blanking_fill.zoom_mode.{key}"),
                )
            })
            .collect(),
    );
    let [fr, fg, fb, fa] = defaults.fade_color;
    let [sr, sg, sb, sa] = defaults.shadow_color;
    for (key, group, label, value, range) in [
        (
            "expand",
            EXTENT,
            "扩展",
            PropertyValue::Float(defaults.expand),
            Some(crate::BLANKING_FILL_MANUAL_RANGE),
        ),
        (
            "aspect",
            EXTENT,
            "宽高比",
            PropertyValue::Float(defaults.aspect),
            Some(crate::BLANKING_FILL_MANUAL_RANGE),
        ),
        (
            "blend_edges",
            LOOK,
            "混合边缘",
            PropertyValue::Float(defaults.blend_edges),
            Some([0.0, 1.0]),
        ),
        (
            "background_blur",
            LOOK,
            "模糊背景",
            PropertyValue::Float(defaults.background_blur),
            Some([0.0, 1.0]),
        ),
        (
            "fade",
            LOOK,
            "渐变量",
            PropertyValue::Float(defaults.fade),
            Some([0.0, 1.0]),
        ),
        (
            "fade_color",
            LOOK,
            "渐变色彩",
            PropertyValue::Color(Color { r: fr, g: fg, b: fb, a: fa }),
            None,
        ),
        (
            "shadow_strength",
            SHADOW,
            "阴影强度",
            PropertyValue::Float(defaults.shadow_strength),
            Some([0.0, 1.0]),
        ),
        (
            "shadow_angle",
            SHADOW,
            "投影角度",
            PropertyValue::Float(defaults.shadow_angle),
            Some([-180.0, 180.0]),
        ),
        (
            "shadow_distance",
            SHADOW,
            "投影距离",
            PropertyValue::Float(defaults.shadow_distance),
            Some([0.0, 1.0]),
        ),
        (
            "shadow_blur",
            SHADOW,
            "阴影模糊",
            PropertyValue::Float(defaults.shadow_blur),
            Some([0.0, 1.0]),
        ),
        (
            "shadow_color",
            SHADOW,
            "阴影色彩",
            PropertyValue::Color(Color { r: sr, g: sg, b: sb, a: sa }),
            None,
        ),
        (
            "stretch_split_lr",
            STRETCH,
            "左右拆分",
            PropertyValue::Bool(defaults.stretch_split[0]),
            None,
        ),
        (
            "stretch_left",
            STRETCH,
            "左侧边缘",
            PropertyValue::Float(defaults.stretch[0]),
            Some([-edge, 0.0]),
        ),
        (
            "stretch_right",
            STRETCH,
            "右侧边缘",
            PropertyValue::Float(defaults.stretch[2]),
            Some([-edge, 0.0]),
        ),
        (
            "stretch_split_tb",
            STRETCH,
            "上下拆分",
            PropertyValue::Bool(defaults.stretch_split[1]),
            None,
        ),
        (
            "stretch_top",
            STRETCH,
            "顶部边缘",
            PropertyValue::Float(defaults.stretch[1]),
            Some([-edge, 0.0]),
        ),
        (
            "stretch_bottom",
            STRETCH,
            "底部边缘",
            PropertyValue::Float(defaults.stretch[3]),
            Some([-edge, 0.0]),
        ),
    ] {
        define_builtin_property(
            properties,
            kind,
            key,
            group,
            label,
            value,
            range.map(|[min, _]| f64::from(min)),
            range.map(|[_, max]| f64::from(max)),
            range.map(|_| if key == "shadow_angle" { 0.1 } else { 0.01 }),
        );
    }
}

fn define_glass_properties(properties: &mut PropertyBag, effect_type: &EffectType) {
    let surface = "玻璃表面";
    let light = "玻璃灯光";
    let shading = "玻璃着色";
    let color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    let enum_options = |parameter, options: &[(&str, &str)]| {
        options
            .iter()
            .map(|(key, label)| {
                ParameterEnumOption::new(
                    *key,
                    *label,
                    format!("mondrian.effect.glass.{parameter}.{key}"),
                )
            })
            .collect()
    };
    define_builtin_property(
        properties,
        effect_type,
        "bump_map",
        surface,
        "凹凸图层",
        PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        effect_type,
        "channel",
        surface,
        "高度通道",
        "lightness",
        enum_options(
            "channel",
            &crate::GlassChannel::OPTIONS.map(|(key, label, _)| (key, label)),
        ),
    );
    for (key, label, default, min, max) in [
        ("softness", "柔化", 20.0, 0.0, 500.0),
        ("height", "高度", 25.0, -100.0, 100.0),
        ("displacement", "折射位移", 100.0, -500.0, 500.0),
    ] {
        define_builtin_property(
            properties,
            effect_type,
            key,
            surface,
            label,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(0.1),
        );
    }
    define_builtin_enum_property(
        properties,
        effect_type,
        "lighting",
        light,
        "光源",
        "effect",
        enum_options(
            "lighting",
            &[("effect", "效果灯"), ("composition", "合成灯")],
        ),
    );
    define_builtin_property(
        properties,
        effect_type,
        "light_intensity",
        light,
        "灯光强度",
        PropertyValue::Float(100.0),
        Some(0.0),
        Some(1000.0),
        Some(0.1),
    );
    define_builtin_property(
        properties,
        effect_type,
        "light_color",
        light,
        "灯光颜色",
        PropertyValue::Color(color),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        effect_type,
        "light_type",
        light,
        "灯光类型",
        "distant",
        enum_options("light_type", &[("distant", "平行光"), ("point", "点光")]),
    );
    define_builtin_property(
        properties,
        effect_type,
        "light_height",
        light,
        "灯光高度",
        PropertyValue::Float(65.0),
        Some(-100.0),
        Some(100.0),
        Some(0.1),
    );
    define_builtin_property(
        properties,
        effect_type,
        "light_position",
        light,
        "灯光位置",
        PropertyValue::Vec2(glam::Vec2::splat(0.5)),
        None,
        None,
        None,
    );
    define_builtin_property(
        properties,
        effect_type,
        "light_direction",
        light,
        "灯光方向",
        PropertyValue::Float(-45.0),
        None,
        None,
        None,
    );
    for (key, label, default, min, max, step) in [
        ("ambient", "环境光", 50.0, 0.0, 200.0, 0.1),
        ("diffuse", "漫反射", 50.0, 0.0, 100.0, 0.1),
        ("specular", "镜面高光", 50.0, 0.0, 100.0, 0.1),
        (
            "roughness",
            "粗糙度",
            crate::glass::GLASS_ROUGHNESS_DEFAULT,
            f64::from(crate::glass::GLASS_ROUGHNESS_MIN),
            0.5,
            0.0001,
        ),
        ("metal", "金属度", 100.0, 0.0, 100.0, 0.1),
    ] {
        define_builtin_property(
            properties,
            effect_type,
            key,
            shading,
            label,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(step),
        );
    }
}

fn define_video_collage_properties(properties: &mut PropertyBag, effect_type: &EffectType) {
    use crate::{video_collage_source_key, VideoCollagePlayback, COLLAGE_MAX_AXIS};
    let group = "拼贴布局";
    for (key, label, default) in [("columns", "网格列数", 3), ("rows", "网格行数", 2)] {
        define_builtin_property(
            properties,
            effect_type,
            key,
            group,
            label,
            PropertyValue::Int(default),
            Some(1.0),
            Some(f64::from(COLLAGE_MAX_AXIS)),
            Some(1.0),
        );
    }
    for (key, label, default, maximum) in [
        ("spacing", "间距", 8.0, 100.0),
        ("roundness", "圆角", 0.0, 100.0),
        ("border_width", "边框宽度", 0.0, 20.0),
    ] {
        define_builtin_property(
            properties,
            effect_type,
            key,
            group,
            label,
            PropertyValue::Float(default),
            Some(0.0),
            Some(maximum),
            Some(0.1),
        );
    }
    define_builtin_property(
        properties,
        effect_type,
        "border_color",
        group,
        "边框颜色",
        PropertyValue::Color(Color::BLACK),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        effect_type,
        "playback",
        "播放",
        "播放模式",
        "sequential",
        VideoCollagePlayback::OPTIONS
            .into_iter()
            .map(|(key, label, _)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.video_collage.playback.{key}"),
                )
            })
            .collect(),
    );
    define_builtin_property(
        properties,
        effect_type,
        "tile_delay",
        "播放",
        "逐格延迟（秒）",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(2.0),
        Some(0.001),
    );
    for row in 0..COLLAGE_MAX_AXIS {
        for column in 0..COLLAGE_MAX_AXIS {
            define_builtin_property(
                properties,
                effect_type,
                &video_collage_source_key(column, row),
                "拼贴来源",
                &format!("第 {} 行第 {} 列", row + 1, column + 1),
                PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
                None,
                None,
                None,
            );
        }
    }
}

/// Bind same-frame picture ports in declaration order. Sharing is local to the
/// consumer and compares the sampling, role and reference (including retime). Missing
/// ports retain their positions so the kernel can apply each role's default.
fn visual_source_ports<const N: usize>(
    graph: &mut EffectGraphBuilderState,
    effect: &EffectNode,
    op: &crate::MultiSourceEffect,
    ids: [&ParameterId; N],
) -> Result<[Option<crate::EffectGraphNodeId>; N], EffectGraphBuildError> {
    let specs = op.ports();
    if specs.len() != N {
        return Err(EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: format!("expected {} picture ports, got {N}", specs.len()),
        });
    }
    let references = ids.map(|id| effect.evaluate_visual_source_parameter(id));
    let mut ports = [None; N];
    let format = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    for (index, (id, spec)) in ids.into_iter().zip(specs).enumerate() {
        let reference =
            references[index].ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: format!("visual source parameter `{id}` is absent or invalid"),
            })?;
        if reference == mondrian_core::VisualSourceReference::Unbound {
            continue;
        }
        ports[index] =
            match references[..index].iter().zip(op.ports()).position(|(other, prior)| {
                prior.role() == spec.role()
                    && prior.sampling() == spec.sampling()
                    && *other == Some(reference)
            }) {
                Some(previous) => ports[previous],
                None => Some(graph.append_visual_source_input(
                    effect,
                    id,
                    format,
                    EffectColorDomainContract::SCENE_LINEAR,
                )?),
            };
    }
    Ok(ports)
}

fn video_collage_graph_builder() -> EffectGraphBuilder {
    let kind = EffectType::VideoCollage;
    let [spacing, roundness, border_width, border_color] =
        ["spacing", "roundness", "border_width", "border_color"]
            .map(|key| builtin_parameter_id(&kind, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let Some(PropertyValue::Color(border)) =
            effect.evaluate_parameter(&border_color, context.time)
        else {
            return Err(invalid("invalid Video Collage border color".into()));
        };
        let authoring = crate::video_collage::video_collage_sources(effect)
            .map_err(|error| invalid(error.to_string()))?;
        let number = |id, default| effect.evaluate_f32_parameter(id, context.time, default);
        let grade = crate::VideoCollageGrade::new(
            authoring.columns,
            authoring.rows,
            number(&spacing, 8.0),
            number(&roundness, 0.0),
            number(&border_width, 0.0),
            [border.r, border.g, border.b, border.a],
        )
        .map_err(|error| invalid(error.to_string()))?;
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let mut producers = HashMap::new();
        let mut history = HashMap::new();
        let sources = authoring
            .tiles
            .iter()
            .map(|tile| {
                if tile.reference == mondrian_core::VisualSourceReference::Unbound {
                    if tile.offset == TimelineTime::ZERO {
                        return Ok(None);
                    }
                    if let Some(&producer) = history.get(&tile.offset) {
                        return Ok(Some(producer));
                    }
                    let producer = graph.append_effect_input_history(format, tile.offset)?;
                    history.insert(tile.offset, producer);
                    return Ok(Some(producer));
                }
                let reference =
                    tile.effective_reference().map_err(|error| invalid(error.to_string()))?;
                if let Some(&producer) = producers.get(&reference) {
                    return Ok(Some(producer));
                }
                let producer = graph.append_visual_source_input_at(
                    effect,
                    &tile.parameter,
                    format,
                    EffectColorDomainContract::SCENE_LINEAR,
                    tile.offset,
                )?;
                producers.insert(reference, producer);
                Ok(Some(producer))
            })
            .collect::<Result<Vec<_>, EffectGraphBuildError>>()?;
        graph.append_video_collage(grade, sources);
        Ok(())
    })
}

fn glass_graph_builder(effect_type: &EffectType) -> EffectGraphBuilder {
    let [bump_map, channel, softness, height, displacement, lighting, light_intensity, light_color, light_type, light_height, light_position, light_direction, ambient, diffuse, specular, roughness, metal] =
        [
            "bump_map",
            "channel",
            "softness",
            "height",
            "displacement",
            "lighting",
            "light_intensity",
            "light_color",
            "light_type",
            "light_height",
            "light_position",
            "light_direction",
            "ambient",
            "diffuse",
            "specular",
            "roughness",
            "metal",
        ]
        .map(|key| builtin_parameter_id(effect_type, key));
    Arc::new(move |effect, context, graph| {
        let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let number = |id, fallback| effect.evaluate_f32_parameter(id, context.time, fallback);
        let menu = |id| effect.evaluate_enum_parameter(id, context.time);
        let channel = menu(&channel)
            .as_deref()
            .and_then(crate::GlassChannel::from_key)
            .ok_or_else(|| invalid("invalid Glass height channel".into()))?;
        let composition_lights = match menu(&lighting).as_deref() {
            Some("effect") => false,
            Some("composition") => true,
            _ => return Err(invalid("invalid Glass lighting mode".into())),
        };
        let light_z = number(&light_height, 65.0);
        let effect_light = match menu(&light_type).as_deref() {
            Some("distant") => crate::GlassEffectLight::Distant {
                direction_degrees: number(&light_direction, -45.0),
                height: light_z,
            },
            Some("point") => {
                let Some(PropertyValue::Vec2(position)) =
                    effect.evaluate_parameter(&light_position, context.time)
                else {
                    return Err(invalid("invalid Glass light position".into()));
                };
                crate::GlassEffectLight::Point { position: position.to_array(), height: light_z }
            }
            _ => return Err(invalid("invalid Glass effect light".into())),
        };
        let Some(PropertyValue::Color(color)) =
            effect.evaluate_parameter(&light_color, context.time)
        else {
            return Err(invalid("invalid Glass light color".into()));
        };
        let grade = crate::GlassGrade::new(
            channel,
            number(&softness, 20.0),
            number(&height, 25.0),
            number(&displacement, 100.0),
            number(&light_intensity, 100.0),
            [color.r, color.g, color.b],
            effect_light,
            crate::GlassMaterial {
                ambient: number(&ambient, 50.0),
                diffuse: number(&diffuse, 50.0),
                specular: number(&specular, 50.0),
                roughness: number(&roughness, crate::glass::GLASS_ROUGHNESS_DEFAULT),
                metal: number(&metal, 100.0),
            },
            composition_lights,
        )
        .map_err(|error| invalid(error.to_string()))?;
        let op = EffectRenderOp::Glass { grade, lighting: None, projection: None };
        match effect.evaluate_visual_source_parameter(&bump_map) {
            Some(mondrian_core::VisualSourceReference::Unbound) => {
                graph.append_unary(op);
            }
            Some(_) => {
                let auxiliary = graph.append_visual_source_input(
                    effect,
                    &bump_map,
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    EffectColorDomainContract::SCENE_LINEAR,
                )?;
                let output = graph.add_auxiliary_effect(
                    graph.current_output(),
                    auxiliary,
                    op,
                    crate::AuxiliaryRole::Map,
                    crate::AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP,
                );
                graph.set_current_output(output);
            }
            None => return Err(invalid("invalid Glass bump map".into())),
        }
        Ok(())
    })
}

fn define_builtin_property(
    properties: &mut PropertyBag,
    effect_type: &EffectType,
    parameter: &str,
    group: &str,
    name: &str,
    value: PropertyValue,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
) {
    let path = effect_type.property_path(parameter);
    let mut descriptor = PropertyDescriptor::new(path, name, value)
        .with_parameter_id(builtin_parameter_id(effect_type, parameter));
    if let (Some(min), Some(max)) = (min, max) {
        let hard_range = ParameterNumericRange::new(min, max).unwrap_or_else(|error| {
            panic!(
                "invalid built-in hard range for {}.{parameter}: {error}",
                effect_type.key()
            )
        });
        // Camera Z has no fixed scene scale. Give the inspector a useful
        // starting span without capping direct entry in physical units.
        let soft_range = if *effect_type == EffectType::DepthBlur
            && matches!(parameter, "source_z_focus" | "source_z_width")
        {
            ParameterNumericRange::new(0., 100.).expect("valid depth range")
        } else {
            hard_range
        };
        let numeric = ParameterNumericContract::new(
            hard_range,
            soft_range,
            step,
            ParameterInvalidValuePolicy::Reject,
        )
        .unwrap_or_else(|error| {
            panic!(
                "invalid built-in numeric contract for {}.{parameter}: {error}",
                effect_type.key()
            )
        });
        descriptor = descriptor
            .with_numeric_contract(builtin_parameter_unit(effect_type, parameter), numeric);
    } else {
        descriptor = descriptor.with_unit(builtin_parameter_unit(effect_type, parameter));
    }
    if matches!(effect_type, EffectType::Lut3D) && parameter == "path" {
        descriptor = descriptor
            .with_cache_impact(ParameterCacheImpact::Resource)
            .with_resource_contract(mondrian_core::ParameterResourceContract::external_file(
                vec!["cube".to_owned()],
            ));
    }
    if *effect_type == EffectType::ColorProfileConverter {
        descriptor = descriptor.with_animatable(false);
        if matches!(parameter, "input_profile" | "output_profile") {
            descriptor = descriptor
                .with_cache_impact(ParameterCacheImpact::Resource)
                .with_resource_contract(mondrian_core::ParameterResourceContract::external_file(
                    vec!["icc".to_owned(), "icm".to_owned()],
                ));
        }
    }
    if matches!(
        (effect_type, parameter),
        (EffectType::Qualifier, "matte_preview") | (EffectType::Scribble, "all_masks")
    ) {
        descriptor = descriptor.with_cache_impact(ParameterCacheImpact::Topology);
    }
    if matches!(
        (effect_type, parameter),
        (
            EffectType::AmbientOcclusion,
            "focal_x" | "focal_y" | "center_x" | "center_y"
        ) | (EffectType::IdMatte, "use_coverage")
            | (EffectType::MultiIdMatte, "id_list")
    ) {
        descriptor = descriptor
            .with_animatable(false)
            .with_cache_impact(ParameterCacheImpact::Topology);
    }
    if matches!(effect_type, EffectType::LumetriColor)
        && matches!(
            parameter,
            "high_dynamic_range" | "hsl_show_mask" | "hsl_invert_mask"
        )
    {
        // COL-01: the HDR switch and the Stage C Show/Invert Mask switches are
        // Bool static toggles, matching the workbook "all Float/Color rows
        // animate; Bool and Enum rows do not" contract.
        descriptor = descriptor.with_animatable(false);
    }
    if matches!(
        effect_type,
        EffectType::Stabilizer | EffectType::PointTracker
    ) {
        descriptor = descriptor.with_animatable(false);
    }
    if clip_motion::static_control(effect_type, parameter)
        || (*effect_type == EffectType::ColorWheel && parameter == "split_view")
    {
        descriptor = descriptor.with_animatable(false);
    }
    if *effect_type == EffectType::RadioWaves && parameter == "frequency" {
        use mondrian_core::automation::ParameterInterpolation::{Hold, Linear};
        // Phase inversion requires the rate to stay between its nonnegative keys.
        descriptor.schema.allowed_interpolations = vec![Hold, Linear];
    }
    if matches!(effect_type, EffectType::VideoCollage)
        && matches!(parameter, "columns" | "rows" | "tile_delay")
    {
        descriptor = descriptor
            .with_cache_impact(ParameterCacheImpact::Topology)
            .with_animatable(false);
    }
    // Keep stored layer-size automation readable while dynamic lens
    // bounds and their origin are unavailable to the inspector.
    let reserved = matches!(effect_type, EffectType::Magnify) && parameter == "resize_layer";
    descriptor.ui_metadata = AnimatablePropertyUiMetadata {
        group_name: Some(group.to_string()),
        supports_spatial: false,
        initially_disabled: reserved,
        hidden_in_inspector: reserved,
        display_order: Some(properties.iter().count() as u32),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    properties.define(descriptor);
}

fn define_builtin_enum_property(
    properties: &mut PropertyBag,
    effect_type: &EffectType,
    parameter: &str,
    group: &str,
    name: &str,
    default_key: &str,
    options: Vec<ParameterEnumOption>,
) {
    let path = effect_type.property_path(parameter);
    let mut descriptor =
        PropertyDescriptor::new(path, name, PropertyValue::Enum(default_key.to_owned()))
            .with_parameter_id(builtin_parameter_id(effect_type, parameter))
            .with_enum_options(options)
            .with_animatable(false);
    if matches!(
        (effect_type, parameter),
        (EffectType::AmbientOcclusion, "camera" | "eye" | "output")
            | (EffectType::DepthBlur, "depth_source")
            | (EffectType::MultiIdMatte, "mode")
            | (EffectType::VideoCollage, "playback")
            | (EffectType::IdMatte | EffectType::ChannelExtract, "channel")
    ) {
        descriptor = descriptor.with_cache_impact(ParameterCacheImpact::Topology);
    }
    descriptor.ui_metadata = AnimatablePropertyUiMetadata {
        group_name: Some(group.to_owned()),
        supports_spatial: false,
        initially_disabled: false,
        hidden_in_inspector: false,
        display_order: Some(properties.iter().count() as u32),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    properties.define(descriptor);
}

fn plasma_enum_options(
    options: &[crate::PlasmaOption],
    parameter: &str,
) -> Vec<ParameterEnumOption> {
    options
        .iter()
        .map(|option| {
            ParameterEnumOption::new(
                option.key.to_string(),
                option.zh.to_string(),
                format!("mondrian.effect.plasma.{parameter}.{}", option.key),
            )
        })
        .collect()
}

/// Plasma centers are the repository's authored f64 3-vector property.
///
/// X/Y accept the project-defined normalized canvas interval; the unused Z
/// slot has its own singleton contract so authored non-zero Z values are
/// rejected by schema-aware editors while the graph builder additionally
/// validates every evaluated value.
fn define_builtin_plasma_center_property(
    properties: &mut PropertyBag,
    effect_type: &EffectType,
    parameter: &str,
    group: &str,
    name: &str,
    center: [f64; 3],
) {
    let contract = |min: f64, max: f64, step: Option<f64>| {
        let range = ParameterNumericRange::new(min, max)
            .unwrap_or_else(|error| panic!("invalid plasma {parameter} hard range: {error}"));
        ParameterNumericContract::new(range, range, step, ParameterInvalidValuePolicy::Reject)
            .unwrap_or_else(|error| panic!("invalid plasma {parameter} numeric contract: {error}"))
    };
    let xy = contract(
        crate::PLASMA_MIN_CENTER,
        crate::PLASMA_MAX_CENTER,
        Some(0.01),
    );
    let z = contract(0.0, 0.0, None);
    let mut descriptor = PropertyDescriptor::new(
        effect_type.property_path(parameter),
        name,
        PropertyValue::DoubleVec3(center),
    )
    .with_parameter_id(builtin_parameter_id(effect_type, parameter))
    .with_channel_numeric_contracts(ParameterUnit::Unitless, [xy, xy, z]);
    descriptor.ui_metadata = AnimatablePropertyUiMetadata {
        group_name: Some(group.to_string()),
        supports_spatial: false,
        initially_disabled: false,
        hidden_in_inspector: false,
        display_order: Some(properties.iter().count() as u32),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    properties.define(descriptor);
}

fn define_builtin_curve_property(
    properties: &mut PropertyBag,
    effect_type: &EffectType,
    parameter: &str,
    group: &str,
    name: &str,
    default_curve: NormalizedCurve,
) {
    let path = effect_type.property_path(parameter);
    let mut descriptor = PropertyDescriptor::new(path, name, PropertyValue::Curve(default_curve))
        .with_parameter_id(builtin_parameter_id(effect_type, parameter))
        .with_animatable(false);
    descriptor.ui_metadata = AnimatablePropertyUiMetadata {
        group_name: Some(group.to_owned()),
        supports_spatial: false,
        initially_disabled: false,
        hidden_in_inspector: false,
        display_order: Some(properties.iter().count() as u32),
        parametric_channel_labels: None,
        parametric_background: None,
    };
    properties.define(descriptor);
}

fn lut_processing_space_options() -> Vec<ParameterEnumOption> {
    [
        ("unassigned", "Unassigned"),
        ("scene_linear", "Scene linear"),
        ("rec709", "Rec. 709"),
        ("srgb", "sRGB"),
        ("rec2020", "Rec. 2020"),
        ("display_p3", "Display P3"),
        ("rec2100_hlg", "Rec. 2100 HLG"),
        ("rec2100_pq", "Rec. 2100 PQ"),
        ("aces_cct", "ACEScct"),
        ("apple_log_bt2020", "Apple Log / BT.2020"),
        ("sony_slog2_sgamut", "Sony S-Log2 / S-Gamut"),
        ("sony_slog3_sgamut3", "Sony S-Log3 / S-Gamut3"),
        ("sony_slog3_sgamut3_cine", "Sony S-Log3 / S-Gamut3.Cine"),
        ("arri_logc3_wide_gamut3", "ARRI LogC3 / Wide Gamut 3"),
        ("arri_logc4_wide_gamut4", "ARRI LogC4 / Wide Gamut 4"),
        (
            "canon_log2_cinema_gamut_d55",
            "Canon Log 2 / Cinema Gamut D55",
        ),
        (
            "canon_log3_cinema_gamut_d55",
            "Canon Log 3 / Cinema Gamut D55",
        ),
        ("panasonic_vlog_vgamut", "Panasonic V-Log / V-Gamut"),
        ("red_log3g10_wide_gamut_rgb", "RED Log3G10 / Wide Gamut RGB"),
        (
            "blackmagic_film_wide_gamut_gen5",
            "Blackmagic Film / Wide Gamut Gen 5",
        ),
        ("dji_dlog_dgamut", "DJI D-Log / D-Gamut"),
        (
            "davinci_intermediate_wide_gamut",
            "DaVinci Intermediate / Wide Gamut",
        ),
    ]
    .into_iter()
    .map(|(key, caption)| {
        ParameterEnumOption::new(
            key,
            caption,
            format!("builtin.lut_3d.processing_space.{key}"),
        )
    })
    .collect()
}

fn lut_processing_domain(key: &str) -> Option<EffectColorDomain> {
    let display_encoded = |color_space| EffectColorDomain::DisplayEncodedRgb { color_space };
    let log = |color_space| EffectColorDomain::LogPerceptualRgb { color_space };
    match key {
        "scene_linear" => Some(EffectColorDomain::SceneLinearRgb),
        "rec709" => Some(display_encoded(ColorSpace::Rec709)),
        "srgb" => Some(display_encoded(ColorSpace::Srgb)),
        "rec2020" => Some(display_encoded(ColorSpace::Rec2020)),
        "display_p3" => Some(display_encoded(ColorSpace::DisplayP3)),
        "rec2100_hlg" => Some(display_encoded(ColorSpace::Rec2100Hlg)),
        "rec2100_pq" => Some(display_encoded(ColorSpace::Rec2100Pq)),
        "aces_cct" => Some(log(ColorSpace::AcesCct)),
        "apple_log_bt2020" => Some(log(ColorSpace::AppleLogBt2020)),
        "sony_slog2_sgamut" => Some(log(ColorSpace::SonySLog2SGamut)),
        "sony_slog3_sgamut3" => Some(log(ColorSpace::SonySLog3SGamut3)),
        "sony_slog3_sgamut3_cine" => Some(log(ColorSpace::SonySLog3SGamut3Cine)),
        "arri_logc3_wide_gamut3" => Some(log(ColorSpace::ArriLogC3WideGamut3)),
        "arri_logc4_wide_gamut4" => Some(log(ColorSpace::ArriLogC4WideGamut4)),
        "canon_log2_cinema_gamut_d55" => Some(log(ColorSpace::CanonLog2CinemaGamutD55)),
        "canon_log3_cinema_gamut_d55" => Some(log(ColorSpace::CanonLog3CinemaGamutD55)),
        "panasonic_vlog_vgamut" => Some(log(ColorSpace::PanasonicVLogVGamut)),
        "red_log3g10_wide_gamut_rgb" => Some(log(ColorSpace::RedLog3G10WideGamutRgb)),
        "blackmagic_film_wide_gamut_gen5" => Some(log(ColorSpace::BlackmagicFilmWideGamutGen5)),
        "dji_dlog_dgamut" => Some(log(ColorSpace::DjiDLogDGamut)),
        "davinci_intermediate_wide_gamut" => Some(log(ColorSpace::DavinciIntermediateWideGamut)),
        _ => None,
    }
}

// Resolve by stored units, never by value. Preparation compares the whole
// schema to the corresponding frozen contract before the evaluator runs.
pub(crate) fn uses_legacy_sharpen_gain(effect: &EffectNode) -> bool {
    effect.effect_type == EffectType::Sharpen
        && effect
            .properties
            .iter()
            .next()
            .is_some_and(|(_, property)| property.descriptor.schema.unit == ParameterUnit::Unitless)
}

pub(crate) fn legacy_sharpen_properties() -> PropertyBag {
    let mut properties = PropertyBag::default();
    let ty = EffectType::Sharpen;
    let range = ParameterNumericRange::new(0., 4.).expect("legacy sharpen range");
    let numeric = ParameterNumericContract::new(
        range,
        range,
        Some(0.01),
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("legacy sharpen contract");
    let mut descriptor = PropertyDescriptor::new(
        ty.property_path("amount"),
        "锐化强度",
        PropertyValue::Float(0.),
    )
    .with_parameter_id(builtin_parameter_id(&ty, "amount"))
    .with_numeric_contract(ParameterUnit::Unitless, numeric);
    descriptor.ui_metadata.group_name = Some("锐化".to_owned());
    descriptor.ui_metadata.display_order = Some(0);
    properties.define(descriptor);
    properties
}

/// Persisted legacy Luma Key contract, kept for schema validation after fresh
/// nodes moved to the workbook dialect.
pub(crate) fn legacy_luma_key_properties() -> PropertyBag {
    let effect_type = EffectType::LumaKey;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "threshold",
        "亮度键",
        "阈值",
        PropertyValue::Float(0.5),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "softness",
        "亮度键",
        "柔化",
        PropertyValue::Float(0.1),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "invert",
        "亮度键",
        "保留暗部",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    properties
}

/// Persisted legacy Chroma Key contract (four keys including invert), kept
/// for schema validation after fresh nodes moved to the six-key dialect.
pub(crate) fn legacy_chroma_key_properties() -> PropertyBag {
    let effect_type = EffectType::ChromaKey;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "key_color",
        "抠像",
        "抠像颜色",
        PropertyValue::Color(Color::from_hex(0x00FF00)),
        None,
        None,
        None,
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "similarity",
        "抠像",
        "相似度",
        PropertyValue::Float(0.2),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "blend",
        "抠像",
        "边缘混合",
        PropertyValue::Float(0.1),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "invert",
        "抠像",
        "保留键色",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    properties
}

/// Frozen legacy White Balance schema: normalized ±1 creative temperature/tint.
pub(crate) fn legacy_white_balance_properties() -> PropertyBag {
    let effect_type = EffectType::WhiteBalance;
    let mut properties = PropertyBag::default();
    for (parameter, name, default, min, max, step) in [
        ("temperature", "色温", 0.0, -1.0, 1.0, 0.01),
        ("tint", "色调", 0.0, -1.0, 1.0, 0.01),
    ] {
        define_builtin_property(
            &mut properties,
            &effect_type,
            parameter,
            "白平衡",
            name,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(step),
        );
    }
    properties
}

/// Frozen legacy Circle & Ellipse schema: one radius, numeric 1..=5 edge width
/// and a lazy Contextual Slider. Old stored bags are validated against exactly
/// these ten descriptors and are never backfilled with v2 fields.
pub(crate) fn legacy_circle_ellipse_properties() -> PropertyBag {
    let effect_type = EffectType::CircleEllipse;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "center",
        "圆形与椭圆",
        "中心",
        PropertyValue::Vec2(glam::Vec2::new(
            crate::CIRCLE_ELLIPSE_DEFAULT_CENTER[0],
            crate::CIRCLE_ELLIPSE_DEFAULT_CENTER[1],
        )),
        Some(-f64::from(crate::CIRCLE_ELLIPSE_MAX_COORDINATE)),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_COORDINATE)),
        Some(1.0),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "radius",
        "圆形与椭圆",
        "半径",
        PropertyValue::Float(crate::CIRCLE_ELLIPSE_DEFAULT_RADIUS),
        Some(-f64::from(crate::CIRCLE_ELLIPSE_MAX_RADIUS)),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_RADIUS)),
        Some(1.0),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "edge",
        "圆形与椭圆",
        "边缘",
        PropertyValue::Float(crate::CIRCLE_ELLIPSE_DEFAULT_EDGE),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MIN_EDGE)),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_EDGE)),
        Some(1.0),
    );
    // Lazy parameter: the legacy schema exposes it and the legacy builder reads
    // it, but it never reaches the grade, the uniform or the cache key.
    define_builtin_property(
        &mut properties,
        &effect_type,
        "context_slider",
        "圆形与椭圆",
        "上下文滑块",
        PropertyValue::Float(crate::CIRCLE_ELLIPSE_DEFAULT_CONTEXT_SLIDER),
        Some(0.0),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_CONTEXT_SLIDER)),
        Some(1.0),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "feather_outer",
        "圆形与椭圆",
        "外侧羽化",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_FEATHER)),
        Some(1.0),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "feather_inner",
        "圆形与椭圆",
        "内侧羽化",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(f64::from(crate::CIRCLE_ELLIPSE_MAX_FEATHER)),
        Some(1.0),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "invert",
        "圆形与椭圆",
        "反转",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "color",
        "圆形与椭圆",
        "颜色",
        PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
        None,
        None,
        None,
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "opacity",
        "圆形与椭圆",
        "不透明度",
        PropertyValue::Float(crate::CIRCLE_ELLIPSE_DEFAULT_OPACITY),
        Some(0.0),
        Some(f64::from(crate::CIRCLE_ELLIPSE_DEFAULT_OPACITY)),
        Some(1.0),
    );
    define_builtin_enum_property(
        &mut properties,
        &effect_type,
        "blend_mode",
        "圆形与椭圆",
        "混合模式",
        "normal",
        mondrian_core::display_labels::blend_mode_options()
            .iter()
            .filter_map(|option| {
                let mode = option.mode?;
                if matches!(mode, mondrian_core::BlendMode::Dissolve) {
                    return None;
                }
                let key = crate::fractal_noise::blend_mode_key(mode);
                Some(ParameterEnumOption::new(
                    key,
                    option.label,
                    format!("mondrian.effect.circle_ellipse.blend_mode.{key}"),
                ))
            })
            .collect(),
    );
    properties
}

/// Frozen legacy Chromatic Aberration schema: the preserved amount-only
/// dialect keeps exactly its original descriptor (group `色差`, label
/// `色差强度`, Float `0..=1`, default `0`, step `.01`, unitless). Old stored
/// bags validate against this contract and are never backfilled with the six
/// v2-exclusive IDs; a fresh bag exposes the additive v2 schema instead.
pub(crate) fn legacy_chromatic_aberration_properties() -> PropertyBag {
    let effect_type = EffectType::ChromaticAberration;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "amount",
        "色差",
        "色差强度",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    properties
}

/// Frozen legacy Gamut Compression schema: the preserved amount-only dialect
/// keeps exactly its original descriptor (group `色域压缩`, label `强度`, Float
/// `0..=1`, default `1`, step `.01`, unitless). Old stored bags validate
/// against this contract and are never backfilled with the three v2-exclusive
/// IDs; a fresh bag exposes the additive v2 schema instead.
pub(crate) fn legacy_gamut_compression_properties() -> PropertyBag {
    let effect_type = EffectType::GamutCompression;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "amount",
        "色域压缩",
        "强度",
        PropertyValue::Float(1.0),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    properties
}

/// Frozen legacy Grain schema: the preserved dialect keeps exactly the two
/// original descriptors (`amount`: Float `0..=1`, default `0`, label `颗粒强度`;
/// `size`: Float `0.1..=4`, default `1`, label `颗粒尺寸`) under group `颗粒`.
/// A legacy bag may store either or both of them (any saved subset) and is
/// never backfilled with any of the 42 v2-exclusive IDs. This helper is public so
/// Frozen legacy Qualifier schema (19 keys), copied verbatim from the pre-KEY-14
/// definition. Old stored nodes keep these descriptors, the legacy
/// `PreparedQualifier` op, hash tag 14, shape tag 15 and the legacy GPU lane.
/// Fresh nodes carry the 41-key HSL Keyer v2 bag in `default_properties_for`.
pub fn legacy_qualifier_properties() -> PropertyBag {
    let effect_type = EffectType::Qualifier;
    let mut properties = PropertyBag::default();
    define_builtin_enum_property(
        &mut properties,
        &effect_type,
        "mode",
        "Qualifier",
        "选择模式",
        "hsl",
        vec![
            ParameterEnumOption::new("hsl", "HSL", "mondrian.effect.qualifier.mode.hsl"),
            ParameterEnumOption::new(
                "three_dimensional",
                "3D",
                "mondrian.effect.qualifier.mode.three_dimensional",
            ),
        ],
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "samples",
        "Qualifier · 3D",
        "采样颜色",
        PropertyValue::QualifierSamples(
            mondrian_core::automation::QualifierSampleSet::green_screen(),
        ),
        None,
        None,
        None,
    );
    for (parameter, label, default, minimum, maximum, step) in [
        ("hue_center", "色相中心", 120.0, 0.0, 360.0, 1.0),
        ("hue_width", "色相宽度", 80.0, 0.0, 360.0, 1.0),
        ("hue_softness", "色相柔化", 20.0, 0.0, 180.0, 1.0),
        ("saturation_low", "饱和度低", 0.2, 0.0, 1.0, 0.01),
        ("saturation_high", "饱和度高", 1.0, 0.0, 1.0, 0.01),
        ("saturation_softness", "饱和度柔化", 0.1, 0.0, 1.0, 0.01),
        ("luminance_low", "亮度低", 0.0, 0.0, 1.0, 0.01),
        ("luminance_high", "亮度高", 1.0, 0.0, 1.0, 0.01),
        ("luminance_softness", "亮度柔化", 0.1, 0.0, 1.0, 0.01),
        ("three_d_tolerance", "3D 容差", 0.12, 0.0, 2.0, 0.01),
        ("three_d_softness", "3D 柔化", 0.08, 0.0, 2.0, 0.01),
        (
            "blur_radius",
            "Matte 羽化",
            0.0,
            0.0,
            crate::MAX_QUALIFIER_BLUR_RADIUS as f64,
            0.1,
        ),
        ("clean_black", "Clean Black", 0.0, 0.0, 0.49, 0.01),
        ("clean_white", "Clean White", 0.0, 0.0, 0.49, 0.01),
    ] {
        define_builtin_property(
            &mut properties,
            &effect_type,
            parameter,
            "Qualifier",
            label,
            PropertyValue::Float(default as f32),
            Some(minimum),
            Some(maximum),
            Some(step),
        );
    }
    define_builtin_property(
        &mut properties,
        &effect_type,
        "denoise_radius",
        "Qualifier · Matte",
        "Denoise 半径",
        PropertyValue::Int(0),
        Some(0.0),
        Some(crate::MAX_QUALIFIER_DENOISE_RADIUS as f64),
        Some(1.0),
    );
    for (parameter, label) in [("invert", "反转 Matte"), ("matte_preview", "Matte 预览")] {
        define_builtin_property(
            &mut properties,
            &effect_type,
            parameter,
            "Qualifier · Matte",
            label,
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    }
    properties
}

/// Fresh KEY-14 Stage-A/B 41-property schema, used for dialect classification.
/// The frozen 39-key Stage-A fresh bag is recognized separately by omitting the
/// two Stage-B filter descriptors (`pre_filter`, `post_filter`).
pub(crate) fn fresh_qualifier_properties() -> PropertyBag {
    default_properties_for(EffectType::Qualifier)
}

/// Legacy Grain schema: tests and callers in sibling crates can explicitly
/// construct a legacy node instead of mutating the fresh v2 bag.
pub fn legacy_grain_properties() -> PropertyBag {
    let effect_type = EffectType::Grain;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "amount",
        "颗粒",
        "颗粒强度",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(1.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "size",
        "颗粒",
        "颗粒尺寸",
        PropertyValue::Float(1.0),
        Some(0.1),
        Some(4.0),
        Some(0.01),
    );
    properties
}

/// Frozen legacy Highlight Recovery schema: the three preserved descriptors
/// (`threshold`: Float `0..=16` default `1` label `起始阈值`; `rolloff`: Float
/// `0.01..=16` default `1` label `过渡宽度`; `strength`: Float `0..=1` default
/// `1` label `恢复强度`) under the original `高光恢复` group. A legacy bag may
/// store any saved subset of these three rows and is never backfilled with the
/// twelve v2-exclusive IDs. This helper is public so tests and callers in
/// sibling crates can explicitly construct a legacy node instead of mutating
/// the fresh fifteen-property v2 bag. The three rows are stored but inert in
/// v2 (never read, hashed or applied there).
pub fn legacy_highlight_recovery_properties() -> PropertyBag {
    let effect_type = EffectType::HighlightRecovery;
    let mut properties = PropertyBag::default();
    for (parameter, label, default, minimum, maximum, step) in [
        ("threshold", "起始阈值", 1.0, 0.0, 16.0, 0.01),
        ("rolloff", "过渡宽度", 1.0, 0.01, 16.0, 0.01),
        ("strength", "恢复强度", 1.0, 0.0, 1.0, 0.01),
    ] {
        define_builtin_property(
            &mut properties,
            &effect_type,
            parameter,
            "高光恢复",
            label,
            PropertyValue::Float(default),
            Some(minimum),
            Some(maximum),
            Some(step),
        );
    }
    properties
}

/// Frozen legacy `builtin.color_wheel` Primaries schema: `offset`
/// (`Vec3`, default `0`, `-2..=2`), `lift` (default `1`, `0..=2`), `gamma`
/// (default `1`, `0.01..=4`) and `gain` (default `1`, `0..=4`) under the
/// original `Primaries` group, with the original labels and steps. A legacy bag
/// may store any saved subset (0–4 keys) of these four and is never backfilled
/// with any of the 35 three-way keys; a three-way bag never stores them.
///
/// This helper is public so tests, projection fixtures and sibling crates can
/// explicitly build a frozen legacy node instead of mutating the fresh
/// three-way v2 bag. The legacy path keeps `PrimariesGrade` /
/// `EffectRenderOp::Primaries`, hash tag 11, shape tag 12, its old CPU/GPU
/// pixels and its GPU admission unchanged.
pub fn legacy_color_wheel_properties() -> PropertyBag {
    let effect_type = EffectType::ColorWheel;
    let mut properties = PropertyBag::default();
    define_builtin_property(
        &mut properties,
        &effect_type,
        "offset",
        "Primaries",
        "Offset",
        PropertyValue::Vec3(glam::Vec3::ZERO),
        Some(-2.0),
        Some(2.0),
        Some(0.001),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "lift",
        "Primaries",
        "Lift",
        PropertyValue::Vec3(glam::Vec3::ONE),
        Some(0.0),
        Some(2.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "gamma",
        "Primaries",
        "Gamma",
        PropertyValue::Vec3(glam::Vec3::ONE),
        Some(0.01),
        Some(4.0),
        Some(0.01),
    );
    define_builtin_property(
        &mut properties,
        &effect_type,
        "gain",
        "Primaries",
        "Gain",
        PropertyValue::Vec3(glam::Vec3::ONE),
        Some(0.0),
        Some(4.0),
        Some(0.01),
    );
    properties
}

fn builtin_parameter_unit(effect_type: &EffectType, parameter: &str) -> ParameterUnit {
    match (effect_type, parameter) {
        (EffectType::LensFlare, "centre_x" | "centre_y") => ParameterUnit::Pixels,
        (EffectType::LensFlare, "brightness" | "blend_with_original") => ParameterUnit::Percent,
        // COL-09 Stage A three-way wheel blocks: the two angle rows of each
        // block are Degrees, the saturation row is Percent. Everything else
        // (tonal thresholds/softness, levels and pickers) is Unitless.
        (
            EffectType::ColorWheel,
            "master_hue_angle"
            | "master_balance_angle"
            | "shadow_hue_angle"
            | "shadow_balance_angle"
            | "midtone_hue_angle"
            | "midtone_balance_angle"
            | "highlight_hue_angle"
            | "highlight_balance_angle",
        ) => ParameterUnit::Degrees,
        (
            EffectType::ColorWheel,
            "master_saturation"
            | "shadow_saturation"
            | "midtone_saturation"
            | "highlight_saturation"
            | "split_percent",
        ) => ParameterUnit::Percent,
        (EffectType::Vignette, "angle_of_view") => ParameterUnit::Degrees,
        (EffectType::Vignette, "pin_highlights") => ParameterUnit::Percent,
        (EffectType::Vignette, "amount" | "center_x" | "center_y" | "intensity" | "feather") => {
            ParameterUnit::Unitless
        }
        (EffectType::AutoCorrect, "temporal_smoothing") => ParameterUnit::TimelineTime,
        (EffectType::AutoCorrect, "scene_detection") => ParameterUnit::Unitless,
        (EffectType::AutoCorrect, "trim_black" | "trim_white" | "blend_with_original") => {
            ParameterUnit::Percent
        }
        (EffectType::AutoCorrect, "neutral_midtones") => ParameterUnit::Normalized,
        // COL-14 Stage-A Shadow/Highlight: radii are rendered-frame pixels;
        // the two trims and the final mix are workbook percentages. The
        // remaining amounts/widths/corrections are plain numbers.
        (EffectType::HighlightRecovery, "shadow_radius" | "highlight_radius") => {
            ParameterUnit::Pixels
        }
        (EffectType::HighlightRecovery, "black_clip" | "white_clip" | "blend_with_original") => {
            ParameterUnit::Percent
        }
        (EffectType::HighlightRecovery, "temporal_smoothing") => ParameterUnit::TimelineTime,
        (EffectType::HighlightRecovery, "scene_detection") => ParameterUnit::Unitless,
        (EffectType::PaintBucket, "fill_point" | "context") => ParameterUnit::Pixels,
        (EffectType::PaintBucket, "tolerance") => ParameterUnit::Unitless,
        (EffectType::PaintBucket, "view_threshold" | "invert_fill") => ParameterUnit::Normalized,
        (EffectType::PaintBucket, "opacity") => ParameterUnit::Percent,
        (EffectType::PixelPolly, "force" | "gravity" | "object" | "start_time") => {
            ParameterUnit::Unitless
        }
        (EffectType::PixelPolly, "spinning") => ParameterUnit::Degrees,
        (EffectType::PixelPolly, "force_center" | "grid_spacing") => ParameterUnit::Pixels,
        (EffectType::PixelPolly, "direction_randomness" | "speed_randomness") => {
            ParameterUnit::Normalized
        }
        (EffectType::BallAction, "grid_spacing" | "scatter" | "displace") => ParameterUnit::Pixels,
        (EffectType::BallAction, "ball_size") => ParameterUnit::Percent,
        (EffectType::BallAction, "scatter_motion" | "twist_angle" | "rotation") => {
            ParameterUnit::Degrees
        }
        (
            EffectType::BallAction,
            "coloring" | "shading" | "displace_property" | "twist_property" | "rotation_axis",
        ) => ParameterUnit::Unitless,
        (
            EffectType::Plasma,
            "alpha_phase" | "phase" | "red_phase" | "green_phase" | "blue_phase",
        ) => ParameterUnit::Unitless,
        (EffectType::Plasma, "circle_1" | "circle_2" | "circle_3" | "circle_4") => {
            ParameterUnit::Normalized
        }
        (
            EffectType::Plasma,
            "circle_1_center" | "circle_2_center" | "circle_3_center" | "circle_4_center"
            | "circle_1_scale" | "circle_2_scale" | "circle_3_scale" | "circle_4_scale" | "depth"
            | "circle_1_type" | "circle_2_type" | "circle_3_type" | "circle_4_type" | "operation",
        ) => ParameterUnit::Unitless,
        (EffectType::TimeDisplacement, "max_displacement_time") => ParameterUnit::TimelineTime,
        (EffectType::TimeDisplacement, _) => ParameterUnit::Unitless,
        (EffectType::VectorMotion, "position" | "anchor") => ParameterUnit::Normalized,
        (EffectType::VectorMotion, "scale" | "scale_width") => ParameterUnit::Percent,
        (EffectType::VectorMotion, "rotation") => ParameterUnit::Degrees,
        (EffectType::VectorMotion, _) => ParameterUnit::Unitless,
        (EffectType::Timewarp, "speed") => ParameterUnit::Percent,
        (EffectType::MotionBlur, "shutter_angle") => ParameterUnit::Degrees,
        (EffectType::MotionBlur, _) => ParameterUnit::Unitless,
        (EffectType::MotionDeblur, "duration") => ParameterUnit::Frames,
        (EffectType::MotionDeblur, "strength" | "sensitivity") => ParameterUnit::Percent,
        (EffectType::MotionDeblur, _) => ParameterUnit::Unitless,
        (EffectType::ParticleSystem, "emitter_position") => ParameterUnit::Normalized,
        (EffectType::PlanarTracker | EffectType::AutoReframe, "reference_frame") => {
            ParameterUnit::Frames
        }
        (
            EffectType::PlanarTracker
            | EffectType::AutoReframe
            | EffectType::RollingShutterRepair
            | EffectType::SphericalStabilizer,
            "rate" | "detail" | "smoothing" | "precision" | "expansion" | "sensitivity"
            | "max_zoom",
        ) => ParameterUnit::Percent,
        (EffectType::PointTracker, "reference_frame" | "smoothing") => ParameterUnit::Frames,
        (EffectType::PointTracker, "search_radius") => ParameterUnit::Pixels,
        (EffectType::CameraTracker, "point_size" | "target_size") => ParameterUnit::Percent,
        (EffectType::CameraTracker, "horizontal_fov") => ParameterUnit::Degrees,
        (EffectType::Stabilizer, "smoothness" | "max_zoom" | "additional_zoom") => {
            ParameterUnit::Percent
        }
        (EffectType::Scribble, "angle") => ParameterUnit::Degrees,
        (EffectType::Scribble, "width" | "spacing" | "spacing_variation") => ParameterUnit::Pixels,
        (EffectType::Scribble, "start" | "end") => ParameterUnit::Percent,
        (EffectType::WriteOn, "position" | "size") => ParameterUnit::Pixels,
        (EffectType::WriteOn, "duration" | "spacing") => ParameterUnit::TimelineTime,
        (EffectType::WriteOn, "hardness" | "opacity") => ParameterUnit::Normalized,
        (EffectType::RadioWaves, "position" | "start_width" | "end_width") => ParameterUnit::Pixels,
        (EffectType::RadioWaves, "orientation" | "direction") => ParameterUnit::Degrees,
        (EffectType::RadioWaves, "lifespan" | "fade_in" | "fade_out") => {
            ParameterUnit::TimelineTime
        }
        (EffectType::RadioWaves, "opacity" | "reflection") => ParameterUnit::Normalized,
        (EffectType::Scribble, "opacity" | "curvature" | "curvature_variation") => {
            ParameterUnit::Normalized
        }
        (EffectType::ParticleSystem, "emitter_size" | "size") => ParameterUnit::Pixels,
        (EffectType::ParticleSystem, "direction" | "spread" | "rotation" | "rotation_random") => {
            ParameterUnit::Degrees
        }
        (
            EffectType::ParticleSystem,
            "lifetime_random" | "speed_random" | "size_random" | "color_variation"
            | "opacity_variation",
        ) => ParameterUnit::Percent,
        (
            EffectType::BasicCorrection,
            "exposure" | "master_exposure" | "red_exposure" | "green_exposure" | "blue_exposure",
        ) => ParameterUnit::Stops,
        (EffectType::HdrGrading, parameter)
            if parameter == "global_exposure"
                || parameter.ends_with("_center")
                || parameter.ends_with("_width")
                || parameter.ends_with("_exposure") =>
        {
            ParameterUnit::Stops
        }
        (EffectType::HueSaturationLightness, "hue") => ParameterUnit::Degrees,
        (EffectType::Qualifier, "hue_center" | "hue_width" | "hue_softness") => {
            ParameterUnit::Degrees
        }
        (EffectType::Qualifier, "blur_radius" | "denoise_radius" | "morph_radius") => {
            ParameterUnit::Pixels
        }
        (EffectType::Qualifier, "garbage_matte_rotation") => ParameterUnit::Degrees,
        (
            EffectType::Qualifier,
            "in_out_ratio"
            | "black_clip"
            | "white_clip"
            | "pre_filter"
            | "post_filter"
            | "shadow"
            | "midtone"
            | "highlight"
            | "garbage_matte_center"
            | "garbage_matte_width"
            | "garbage_matte_height"
            | "garbage_matte_softness",
        ) => ParameterUnit::Unitless,
        (EffectType::Crop, "left" | "top" | "right" | "bottom") => ParameterUnit::Percent,
        (EffectType::Crop, "feather") => ParameterUnit::Pixels,
        (EffectType::GaussianBlur, "radius") => ParameterUnit::Pixels,
        (EffectType::Invert, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::BoxBlur, "radius") => ParameterUnit::Pixels,
        (EffectType::DirectionalBlur, "length") => ParameterUnit::Pixels,
        (EffectType::DropShadow, "direction") => ParameterUnit::Degrees,
        (EffectType::DropShadow, "distance" | "softness") => ParameterUnit::Pixels,
        (EffectType::ChannelMixer, "red_red" | "red_green" | "red_blue" | "red_constant")
        | (
            EffectType::ChannelMixer,
            "green_red" | "green_green" | "green_blue" | "green_constant",
        )
        | (EffectType::ChannelMixer, "blue_red" | "blue_green" | "blue_blue" | "blue_constant") => {
            ParameterUnit::Percent
        }
        (EffectType::DirectionalBlur, "direction") => ParameterUnit::Degrees,
        (EffectType::Flip, "centre_x" | "centre_y") => ParameterUnit::Pixels,
        (EffectType::Flip, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::Ripple, "radius") => ParameterUnit::Percent,
        (EffectType::Ripple, "centre_x" | "centre_y") => ParameterUnit::Pixels,
        (EffectType::Ripple, "wave_width" | "wave_height") => ParameterUnit::Pixels,
        (EffectType::WaveWarp, "wave_width" | "wave_height") => ParameterUnit::Pixels,
        (EffectType::WaveWarp, "direction" | "phase") => ParameterUnit::Degrees,
        (EffectType::Transform, "anchor_x" | "anchor_y" | "position_x" | "position_y") => {
            ParameterUnit::Pixels
        }
        (EffectType::Transform, "uniform_scale" | "scale_width" | "scale_height" | "opacity") => {
            ParameterUnit::Percent
        }
        (EffectType::Transform, "skew" | "skew_axis" | "rotation" | "shutter_angle") => {
            ParameterUnit::Degrees
        }
        (EffectType::LensDistortion, "fov") => ParameterUnit::Degrees,
        (EffectType::LensDistortion, "centre_x" | "centre_y") => ParameterUnit::Pixels,
        (EffectType::Mirror, "angle") => ParameterUnit::Degrees,
        (EffectType::Mirror, "centre_x") => ParameterUnit::Pixels,
        (EffectType::Mirror, "centre_y") => ParameterUnit::Pixels,
        (EffectType::Split, "point_a_x" | "point_a_y" | "point_b_x" | "point_b_y" | "split") => {
            ParameterUnit::Pixels
        }
        (
            EffectType::WireRemoval,
            "point_a_x" | "point_a_y" | "point_b_x" | "point_b_y" | "thickness",
        ) => ParameterUnit::Pixels,
        (EffectType::WireRemoval, "mirror_blend") => ParameterUnit::Normalized,
        (
            EffectType::SimpleWireRemoval,
            "point_a_x" | "point_a_y" | "point_b_x" | "point_b_y" | "thickness",
        ) => ParameterUnit::Pixels,
        (EffectType::SimpleWireRemoval, "mirror_blend") => ParameterUnit::Normalized,
        (EffectType::RoughenEdges, "border" | "offset") => ParameterUnit::Pixels,
        (EffectType::EyedropperFill, "sample_x" | "sample_y" | "sample_radius") => {
            ParameterUnit::Pixels
        }
        (EffectType::EyedropperFill, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::RoughenEdges, "scale" | "stretch") => ParameterUnit::Percent,
        (EffectType::RoughenEdges, "evolution") => ParameterUnit::Degrees,
        (EffectType::Ramp, "start" | "end") => ParameterUnit::Pixels,
        (EffectType::FourColorGradient, "point_1" | "point_2" | "point_3" | "point_4") => {
            ParameterUnit::Pixels
        }
        (EffectType::FourColorGradient, "blend") => ParameterUnit::Pixels,
        (EffectType::FourColorGradient, "opacity") => ParameterUnit::Percent,
        (
            EffectType::Checkerboard,
            "anchor" | "corner" | "width" | "height" | "feather_width" | "feather_height",
        ) => ParameterUnit::Pixels,
        (EffectType::Checkerboard, "opacity") => ParameterUnit::Percent,
        (EffectType::CellPattern, "size" | "offset") => ParameterUnit::Pixels,
        (EffectType::Fractal, "hue" | "cycle_offset") => ParameterUnit::Degrees,
        (EffectType::Fractal, "overlay" | "transparency" | "edge_highlight") => {
            ParameterUnit::Normalized
        }
        (
            EffectType::Grid,
            "anchor" | "corner" | "width" | "height" | "border" | "feather_width"
            | "feather_height",
        ) => ParameterUnit::Pixels,
        (EffectType::Grid, "opacity") => ParameterUnit::Percent,
        (
            EffectType::CircleEllipse,
            "center" | "radius" | "radius_y" | "edge" | "feather_outer" | "feather_inner",
        ) => ParameterUnit::Pixels,
        (EffectType::CircleEllipse, "opacity") => ParameterUnit::Percent,
        (EffectType::ColorOffset, "red_phase" | "green_phase" | "blue_phase") => {
            ParameterUnit::Pixels
        }
        (EffectType::LinearColorKey, "tolerance" | "softness") => ParameterUnit::Percent,
        (EffectType::Sharpen | EffectType::UnsharpMask, "amount") => ParameterUnit::Percent,
        (EffectType::UnsharpMask, "radius") => ParameterUnit::Pixels,
        (EffectType::HueSaturation, "hue") => ParameterUnit::Degrees,
        (EffectType::HueSaturation, "saturation") => ParameterUnit::Percent,
        (EffectType::HueSaturation, "lightness") => ParameterUnit::Percent,
        (EffectType::HueSaturation, "tint_hue") => ParameterUnit::Degrees,
        (EffectType::HueSaturation, "tint_saturation") => ParameterUnit::Percent,
        (EffectType::HueSaturation, "tint_lightness") => ParameterUnit::Percent,
        (EffectType::Kaleidoscope, "center_x") => ParameterUnit::Pixels,
        (EffectType::Kaleidoscope, "center_y") => ParameterUnit::Pixels,
        (EffectType::Kaleidoscope, "size") => ParameterUnit::Percent,
        (EffectType::Kaleidoscope, "rotation") => ParameterUnit::Degrees,
        (EffectType::Scatter, "amount") => ParameterUnit::Pixels,
        (EffectType::BrushStrokes, "size") | (EffectType::BrushStrokes, "length") => {
            ParameterUnit::Pixels
        }
        (EffectType::BrushStrokes, "angle") => ParameterUnit::Degrees,
        (EffectType::BrushStrokes, "blend_with_original") => ParameterUnit::Normalized,
        (EffectType::Tint, "amount") => ParameterUnit::Percent,
        (EffectType::Vibrance, "vibrance") => ParameterUnit::Percent,
        (EffectType::Vibrance, "saturation") => ParameterUnit::Percent,
        (EffectType::Tritone, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::RadialBlur, "centre_x") => ParameterUnit::Pixels,
        (EffectType::RadialBlur, "centre_y") => ParameterUnit::Pixels,
        (EffectType::Convolution, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::Offset, "shift_x") => ParameterUnit::Pixels,
        (EffectType::Offset, "shift_y") => ParameterUnit::Pixels,
        (EffectType::Offset, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::Twirl, "angle") => ParameterUnit::Degrees,
        (EffectType::Twirl, "radius") => ParameterUnit::Percent,
        (EffectType::Twirl, "centre_x") => ParameterUnit::Pixels,
        (EffectType::Twirl, "centre_y") => ParameterUnit::Pixels,
        (EffectType::Spherize, "radius") => ParameterUnit::Pixels,
        (EffectType::Spherize, "centre_x") => ParameterUnit::Pixels,
        (EffectType::Spherize, "centre_y") => ParameterUnit::Pixels,
        (EffectType::Magnify, "centre_x" | "centre_y" | "size" | "feather") => {
            ParameterUnit::Pixels
        }
        (EffectType::Magnify, "magnification" | "opacity") => ParameterUnit::Percent,
        (EffectType::Magnify, "resize_layer") => ParameterUnit::Normalized,
        (EffectType::Dent, "centre_x" | "centre_y") => ParameterUnit::Pixels,
        (EffectType::Dent, "size" | "strength") => ParameterUnit::Normalized,
        (EffectType::Warp, "bend" | "horizontal_distortion" | "vertical_distortion") => {
            ParameterUnit::Percent
        }
        (
            EffectType::ChangeToColor,
            "hue" | "lightness" | "saturation" | "softness" | "view_matte",
        ) => ParameterUnit::Normalized,
        (EffectType::Noise, "amount") => ParameterUnit::Percent,
        (EffectType::Bevel, "thickness") => ParameterUnit::Pixels,
        (EffectType::Bevel, "angle") => ParameterUnit::Degrees,
        (EffectType::Bevel, "intensity") => ParameterUnit::Normalized,
        (EffectType::MotionTile, "center_x") => ParameterUnit::Pixels,
        (EffectType::MotionTile, "center_y") => ParameterUnit::Pixels,
        (EffectType::MotionTile, "tile_width") => ParameterUnit::Percent,
        (EffectType::MotionTile, "tile_height") => ParameterUnit::Percent,
        (EffectType::MotionTile, "output_width") => ParameterUnit::Percent,
        (EffectType::MotionTile, "output_height") => ParameterUnit::Percent,
        (EffectType::MotionTile, "phase") => ParameterUnit::Pixels,
        (EffectType::MotionTile, "horizontal_phase") => ParameterUnit::Normalized,
        (EffectType::BlackAndWhite, "red")
        | (EffectType::BlackAndWhite, "yellow")
        | (EffectType::BlackAndWhite, "green")
        | (EffectType::BlackAndWhite, "cyan")
        | (EffectType::BlackAndWhite, "blue")
        | (EffectType::BlackAndWhite, "magenta") => ParameterUnit::Percent,
        (EffectType::BlackAndWhite, "tint_amount") => ParameterUnit::Normalized,
        (EffectType::CornerPin, "top_left_x")
        | (EffectType::CornerPin, "top_left_y")
        | (EffectType::CornerPin, "top_right_x")
        | (EffectType::CornerPin, "top_right_y")
        | (EffectType::CornerPin, "bottom_left_x")
        | (EffectType::CornerPin, "bottom_left_y")
        | (EffectType::CornerPin, "bottom_right_x")
        | (EffectType::CornerPin, "bottom_right_y") => ParameterUnit::Normalized,
        (EffectType::TurbulentDisplace, "amount")
        | (EffectType::TurbulentDisplace, "size")
        | (EffectType::TurbulentDisplace, "offset_x")
        | (EffectType::TurbulentDisplace, "offset_y") => ParameterUnit::Pixels,
        (EffectType::Glow, "radius") => ParameterUnit::Pixels,
        (EffectType::Glow, "color_phase") => ParameterUnit::Degrees,
        (EffectType::FractalNoise, "offset_turbulence") => ParameterUnit::Pixels,
        (EffectType::FractalNoise, "rotation" | "sub_rotation" | "evolution") => {
            ParameterUnit::Degrees
        }
        (EffectType::Keylight, "preblur" | "edge_shrink" | "edge_feather") => ParameterUnit::Pixels,
        (EffectType::Keylight, "inner_matte" | "outer_matte") => ParameterUnit::Percent,
        (
            EffectType::MatteRefine,
            "other_edge_radius" | "smooth" | "feather" | "shift_edge" | "expand_radius",
        ) => ParameterUnit::Pixels,
        (EffectType::MatteRefine, "contrast" | "clean_amount" | "tremor_amount") => {
            ParameterUnit::Percent
        }
        (EffectType::MatteRefine, "shutter_angle_degrees") => ParameterUnit::Degrees,
        (EffectType::Choker, "choke") => ParameterUnit::Pixels,
        (EffectType::ColorBalance, "shadow_red" | "shadow_green" | "shadow_blue")
        | (EffectType::ColorBalance, "midtone_red" | "midtone_green" | "midtone_blue")
        | (EffectType::ColorBalance, "highlight_red" | "highlight_green" | "highlight_blue") => {
            ParameterUnit::Percent
        }
        (EffectType::Minimax, "radius") => ParameterUnit::Pixels,
        (EffectType::Median, "radius") => ParameterUnit::Pixels,
        (EffectType::ChannelBlur, "red_blur" | "green_blur" | "blue_blur" | "alpha_blur") => {
            ParameterUnit::Pixels
        }
        (
            EffectType::SpillSuppressor,
            "suppression"
            | "tolerance"
            | "desaturation"
            | "spill_range"
            | "colour_correction"
            | "luminance_correction",
        ) => ParameterUnit::Percent,
        (
            EffectType::MatteRefine,
            "edge_detail" | "view_edge_region" | "view_map" | "more_motion_blur",
        ) => ParameterUnit::Normalized,
        (EffectType::Stroke | EffectType::MaskPathStroke, "brush_size") => ParameterUnit::Pixels,
        (EffectType::Stroke | EffectType::MaskPathStroke, "brush_hardness" | "opacity") => {
            ParameterUnit::Normalized
        }
        (EffectType::Stroke | EffectType::MaskPathStroke, "start" | "end" | "spacing") => {
            ParameterUnit::Percent
        }
        (EffectType::Vegas, "width" | "preblur" | "tolerance") => ParameterUnit::Pixels,
        (EffectType::Vegas, "rotation") => ParameterUnit::Degrees,
        (
            EffectType::Vegas,
            "hardness" | "start_opacity" | "mid_opacity" | "mid_position" | "end_opacity"
            | "length" | "random_phase",
        ) => ParameterUnit::Normalized,
        (
            EffectType::Vegas,
            "threshold" | "path" | "selected_contour" | "segments" | "random_seed",
        ) => ParameterUnit::Unitless,
        (EffectType::Fill, "feather_x" | "feather_y") => ParameterUnit::Pixels,
        (EffectType::Fill, "all_masks" | "opacity") => ParameterUnit::Normalized,
        (EffectType::DustScratches, "radius") => ParameterUnit::Pixels,
        (EffectType::DustScratches, "threshold") => ParameterUnit::Normalized,
        (
            EffectType::Denoise,
            "detail_radius" | "matte_blur" | "sample_size" | "preview_width" | "preview_height"
            | "preview_center",
        ) => ParameterUnit::Pixels,
        (EffectType::Denoise, key) if denoise::SAMPLE_POINTS.contains(&key) => {
            ParameterUnit::Pixels
        }
        (EffectType::Denoise, "blend_amount" | "temporal_amount") => ParameterUnit::Percent,
        (EffectType::Deflicker, "black_point" | "midpoint" | "white_point" | "sample_size") => {
            ParameterUnit::Pixels
        }
        (
            EffectType::Denoise,
            "texture" | "solid_cleanup" | "motion_sensitivity" | "detail_threshold"
            | "match_tolerance" | "match_softness",
        ) => ParameterUnit::Normalized,
        (EffectType::Grain, "blend_amount") => ParameterUnit::Percent,
        (EffectType::Grain, "matte_blur") => ParameterUnit::Pixels,
        (EffectType::Grain, "preview_center" | "preview_width" | "preview_height") => {
            ParameterUnit::Pixels
        }
        (EffectType::Grain, "match_tolerance" | "match_softness") => ParameterUnit::Normalized,
        (EffectType::KeyCleaner, "other_edge_radius") => ParameterUnit::Pixels,
        (EffectType::KeyCleaner, "reduce_chatter") => ParameterUnit::Normalized,
        (EffectType::KeyCleaner, "alpha_contrast" | "strength") => ParameterUnit::Percent,
        // The window radius is in pixels and the gate is a percentage of the
        // normalised luma range, matching the dump's "阈值 0.1–100".
        (EffectType::SmartBlur | EffectType::BilateralBlur, "radius") => ParameterUnit::Pixels,
        (EffectType::SmartBlur | EffectType::BilateralBlur, "threshold") => ParameterUnit::Percent,
        (EffectType::ChromaticAberrationRemoval, "lateral" | "longitudinal") => {
            ParameterUnit::Pixels
        }
        (EffectType::ChromaticAberrationRemoval, "centre") => ParameterUnit::Normalized,
        // Prism Blur v2: the canonical centre and the radial dispersion
        // distance are normalized to the frame; the three optical strengths
        // and the vignette size/sharpness stay unitless.
        (EffectType::ChromaticAberration, "position" | "aberration_distance") => {
            ParameterUnit::Normalized
        }
        (EffectType::Basic3D, "swivel" | "tilt") => ParameterUnit::Degrees,
        (EffectType::Basic3D, "distance") => ParameterUnit::Pixels,
        (EffectType::Basic3D, "specular") => ParameterUnit::Normalized,
        (EffectType::CameraView, "longitude" | "latitude" | "roll") => ParameterUnit::Degrees,
        (EffectType::CameraView, "focal_length") => ParameterUnit::Pixels,
        (EffectType::CameraView, "zoom") => ParameterUnit::Percent,
        (EffectType::CameraView, "fill_alpha") => ParameterUnit::Normalized,
        (EffectType::BlankingFill, "shadow_angle") => ParameterUnit::Degrees,
        (
            EffectType::BlankingFill,
            "crop_left" | "crop_right" | "crop_top" | "crop_bottom" | "blend_edges"
            | "background_blur" | "fade" | "shadow_strength" | "shadow_distance" | "shadow_blur"
            | "stretch_left" | "stretch_right" | "stretch_top" | "stretch_bottom",
        ) => ParameterUnit::Normalized,
        // The patch points are authored in a reference box, not in frame pixels,
        // and the quality option is an iteration count, so neither carries a unit.
        (EffectType::BezierWarp, _) => ParameterUnit::Unitless,
        (
            EffectType::VrRotateSphere,
            "horizontal_fov" | "vertical_fov" | "tilt_x" | "pan_y" | "roll_z",
        ) => ParameterUnit::Degrees,
        (EffectType::VrConverter, "output_width") => ParameterUnit::Pixels,
        (EffectType::VrConverter, "fov" | "tilt_x" | "pan_y" | "roll_z") => ParameterUnit::Degrees,
        (EffectType::VrConverter, _) => ParameterUnit::Unitless,
        (EffectType::VrRotateSphere, _) => ParameterUnit::Unitless,
        (
            EffectType::VrSphereToPlane,
            "horizontal_fov" | "projection_tilt_x" | "projection_tilt_y" | "projection_tilt_z",
        ) => ParameterUnit::Degrees,
        (EffectType::VrSphereToPlane, _) => ParameterUnit::Unitless,
        (
            EffectType::VrProject2D,
            "horizontal_fov" | "vertical_fov" | "scale" | "stereo_disparity" | "source_tilt_x"
            | "source_pan_y" | "source_roll_z" | "projection_tilt_x" | "projection_pan_y"
            | "projection_roll_z",
        ) => ParameterUnit::Degrees,
        (EffectType::VrProject2D, "feather") => ParameterUnit::Percent,
        (EffectType::VrProject2D, _) => ParameterUnit::Unitless,
        (EffectType::PhotoFilter, "density") => ParameterUnit::Percent,
        (EffectType::DisplacementMap, "horizontal_amount" | "vertical_amount")
        | (EffectType::GrowBounds, "pixels") => ParameterUnit::Pixels,
        (EffectType::Smear, "mask_offset") => ParameterUnit::Normalized,
        (EffectType::Smear, "mask_rotation") => ParameterUnit::Degrees,
        (EffectType::Smear | EffectType::Reshape, "percent") => ParameterUnit::Percent,
        (EffectType::DetailPreservingUpscale, "scale" | "reduce_noise" | "detail") => {
            ParameterUnit::Percent
        }
        (EffectType::Glass, "height" | "displacement" | "softness" | "light_height") => {
            ParameterUnit::Pixels
        }
        (EffectType::Glass, "light_direction") => ParameterUnit::Degrees,
        (EffectType::VectorBlur, "amount" | "map_softness") => ParameterUnit::Pixels,
        (EffectType::VectorBlur, "angle_offset") => ParameterUnit::Degrees,
        (EffectType::LightRays, "angle") => ParameterUnit::Degrees,
        (EffectType::LightRays, "center") => ParameterUnit::Normalized,
        (EffectType::CameraLensBlur, "radius") => ParameterUnit::Pixels,
        (EffectType::CameraLensBlur, "rotation") => ParameterUnit::Degrees,
        (EffectType::CameraLensBlur, "roundness" | "saturation" | "gain") => ParameterUnit::Percent,
        (EffectType::CameraLensBlur, "focal_distance" | "threshold") => ParameterUnit::Normalized,
        (EffectType::AmbientOcclusion, "focal_x" | "focal_y" | "center_x" | "center_y") => {
            ParameterUnit::Pixels
        }
        (EffectType::MultiIdMatte, "edge_expansion") | (EffectType::IdMatte, "feather") => {
            ParameterUnit::Pixels
        }
        (EffectType::FieldDepth, "max_radius") => ParameterUnit::Pixels,
        (EffectType::DepthBlur, "radius_x" | "radius_y") => ParameterUnit::Pixels,
        (EffectType::DepthBlur, "focal_point" | "depth_of_field") => ParameterUnit::Normalized,
        (EffectType::DepthBlur, "z_scale") => ParameterUnit::Percent,
        (EffectType::EnvironmentMap, "horizontal_pan") => ParameterUnit::Degrees,
        (EffectType::EnvironmentMap, "lens_distortion") => ParameterUnit::Percent,
        (EffectType::SurfaceMap, "radius" | "offset") => ParameterUnit::Pixels,
        (
            EffectType::SurfaceMap,
            "rotation_x" | "rotation_y" | "rotation_z" | "light_direction",
        ) => ParameterUnit::Degrees,
        (
            EffectType::SurfaceMap,
            "light_height" | "light_intensity" | "ambient" | "diffuse" | "specular" | "metal"
            | "reflective",
        ) => ParameterUnit::Percent,
        (EffectType::LightingEffects, key) => lighting_effects::parameter_unit(key),
        (EffectType::Paint, key) => paint::parameter_unit(key),
        (EffectType::Liquify, key) => liquify::parameter_unit(key),
        (EffectType::FilmDamage, key) => film_damage::parameter_unit(key),
        (EffectType::CleanPlate, "edge_extension") => ParameterUnit::Pixels,
        (EffectType::ObjectRemoval, "edge_extension" | "blend_soften") => ParameterUnit::Pixels,
        (EffectType::DeadPixelFixer, "patch_size") => ParameterUnit::Pixels,
        (EffectType::DeadPixelFixer, "patch_feather") => ParameterUnit::Percent,
        (EffectType::AdvancedLightning, "origin" | "context" | "forking" | "decay_main_core") => {
            ParameterUnit::Normalized
        }
        (
            EffectType::AdvancedLightning,
            "core_radius" | "glow_radius" | "minimum_fork_distance",
        ) => ParameterUnit::Pixels,
        (
            EffectType::AdvancedLightning,
            "core_opacity"
            | "glow_opacity"
            | "alpha_obstacle"
            | "termination_threshold"
            | "core_drain"
            | "fork_strength"
            | "fork_variation",
        ) => ParameterUnit::Percent,
        (EffectType::Caustics, key) => caustics::parameter_unit(key),
        (EffectType::CardDance, key) => card_dance::parameter_unit(key),
        (EffectType::Shatter, key) => shatter::parameter_unit(key),
        (EffectType::Foam, key) => foam::parameter_unit(key),
        (
            EffectType::WaveWorld,
            "yaw" | "pitch" | "source_1_angle" | "source_2_angle" | "source_1_phase"
            | "source_2_phase",
        ) => ParameterUnit::Degrees,
        (EffectType::WaveWorld, "preroll") => ParameterUnit::TimelineTime,
        (EffectType::WaveWorld, "source_1_position" | "source_2_position") => ParameterUnit::Pixels,
        (EffectType::Fog3D, "opacity" | "scattering" | "layer_contribution") => {
            ParameterUnit::Percent
        }
        (EffectType::Fog3D, "fog_background") => ParameterUnit::Normalized,
        (EffectType::VideoCollage, "spacing" | "border_width") => ParameterUnit::Pixels,
        (EffectType::VideoCollage, "roundness") => ParameterUnit::Percent,
        (EffectType::Glass, "light_position") => ParameterUnit::Normalized,
        (EffectType::Glass, "light_intensity" | "ambient" | "diffuse" | "specular" | "metal") => {
            ParameterUnit::Percent
        }
        (EffectType::Colorama, "phase_shift") => ParameterUnit::Degrees,
        (EffectType::Colorama, "blend_with_original") => ParameterUnit::Percent,
        (
            EffectType::Colorama,
            "modify_alpha"
            | "change_empty_pixels"
            | "matching_tolerance"
            | "matching_softness"
            | "composite_on_layer",
        ) => ParameterUnit::Normalized,
        (EffectType::LightSweep, "width" | "edge_thickness") => ParameterUnit::Pixels,
        (EffectType::LightSweep, "direction") => ParameterUnit::Degrees,
        (EffectType::LightSweep, "sweep_intensity" | "edge_intensity") => ParameterUnit::Percent,
        (EffectType::Beam, "thickness_start" | "thickness_end") => ParameterUnit::Pixels,
        (EffectType::Beam, "start" | "end") => ParameterUnit::Normalized,
        // The visible length, the highlight phase, the falloff, the
        // perspective scale and the compositing weight are plain numbers.
        (EffectType::Beam, "length" | "time" | "softness" | "perspective" | "composite") => {
            ParameterUnit::Unitless
        }
        (EffectType::Strobe, "blend_with_original" | "random_probability") => {
            ParameterUnit::Percent
        }
        // The schedule and the seed are plain numbers; the labels carry the
        // seconds, so no unit is attached here.
        (EffectType::Strobe, "duration" | "interval" | "random_seed") => ParameterUnit::Unitless,
        (EffectType::Cartoon, "detail_radius" | "width") => ParameterUnit::Pixels,
        (
            EffectType::Cartoon,
            "detail_threshold" | "shadow_smoothness" | "threshold" | "softness" | "opacity"
            | "edge_enhance",
        ) => ParameterUnit::Percent,
        // The step count, the black level offset, the contrast ratio and the
        // render mode are plain numbers, so they carry no unit.
        (EffectType::Cartoon, "shadow_steps" | "edge_black_level" | "edge_contrast" | "render") => {
            ParameterUnit::Unitless
        }
        // The light point is normalized to the frame; the projection distance
        // is the depth of the shadow plane and the softness is a percentage of
        // the shorter frame side.
        (EffectType::RadialShadow, "light") => ParameterUnit::Normalized,
        (EffectType::RadialShadow, "projection_distance") => ParameterUnit::Pixels,
        (EffectType::RadialShadow, "softness") => ParameterUnit::Percent,
        // The opacity, the colour weight and the toggles are plain numbers that
        // already carry their own scale.
        (EffectType::RadialShadow, "opacity" | "color_influence" | "resize_layer") => {
            ParameterUnit::Unitless
        }
        // The strength, the grain, the halation, the glow and the fade are
        // percentages; the contrast excursion is a signed plain-number offset.
        (EffectType::FilmLook, "strength" | "grain" | "halation" | "glow" | "fade") => {
            ParameterUnit::Percent
        }
        (EffectType::FilmLook, "contrast") => ParameterUnit::Unitless,
        // The smoothing, the zoom amount, the centre exclusion and the four
        // channel strengths are percentages of their documented scale; the
        // legacy and current centres are normalized to the frame.
        (EffectType::ZoomBlur, "smoothness" | "zoom" | "centre_exclusion") => {
            ParameterUnit::Percent
        }
        (
            EffectType::ZoomBlur,
            "relative_red" | "relative_green" | "relative_blue" | "relative_alpha",
        ) => ParameterUnit::Percent,
        (EffectType::ZoomBlur, "x_position" | "y_position" | "position") => {
            ParameterUnit::Normalized
        }
        // The menus and the inert toggles are plain numbers that already carry
        // their own scale.
        (
            EffectType::ZoomBlur,
            "blur_type" | "channel_adjust" | "center_position" | "advanced_controls" | "quality"
            | "border_type" | "follow_sizing" | "blur_alpha",
        ) => ParameterUnit::Unitless,
        // The fold position is normalized to the frame; the two directions are
        // degrees, the fold radius is pixels and the back page opacity is a
        // percentage. The menus, the back page offset and the paper colour are
        // plain numbers that already carry their own scale.
        (EffectType::PageTurn, "fold_position") => ParameterUnit::Normalized,
        (EffectType::PageTurn, "fold_direction" | "light_direction") => ParameterUnit::Degrees,
        (EffectType::PageTurn, "fold_radius") => ParameterUnit::Pixels,
        (EffectType::PageTurn, "back_opacity") => ParameterUnit::Percent,
        (EffectType::PageTurn, "controls" | "render" | "back_page" | "paper_colour") => {
            ParameterUnit::Unitless
        }
        // The layer is a slot number and the size mode is a menu; both carry
        // their own scale. The two matte controls are percentages and the blur
        // radius is measured in pixels.
        (EffectType::DifferenceMatte, "layer" | "size_mode") => ParameterUnit::Unitless,
        (EffectType::DifferenceMatte, "tolerance" | "softness") => ParameterUnit::Percent,
        (EffectType::DifferenceMatte, "blur") => ParameterUnit::Pixels,
        // The layer is a slot number, the two menus carry their own scale and
        // the mix with the original image is already authored in `0..=1`, so
        // nothing is a percentage here.
        (EffectType::Blend, "layer" | "mode" | "blend_with_original" | "size_mode") => {
            ParameterUnit::Unitless
        }
        // The layer is a slot number, the four menus carry their own scale and
        // the mix with the original image is authored in percent.
        (
            EffectType::CompoundArithmetic,
            "layer" | "operator" | "channels" | "overflow" | "stretch",
        ) => ParameterUnit::Unitless,
        (EffectType::CompoundArithmetic, "blend_with_original") => ParameterUnit::Percent,
        (EffectType::Calculations, "second_opacity") => ParameterUnit::Normalized,
        // The layer is a slot number, the size mode is a menu and the invert
        // flag is a toggle; the radius is measured in pixels.
        (EffectType::CompoundBlur, "blur_layer" | "size_mode" | "invert_blur") => {
            ParameterUnit::Unitless
        }
        (EffectType::CompoundBlur, "max_blur") => ParameterUnit::Pixels,
        // The layer is a slot number, the contrast is a scale and the placement
        // is a menu; the light direction is measured in degrees.
        (EffectType::Texturize, "texture_layer" | "texture_contrast" | "texture_placement") => {
            ParameterUnit::Unitless
        }
        (EffectType::Texturize, "light_direction") => ParameterUnit::Degrees,
        // The softness is the only length the window honours in pixels; the
        // rotation and the shadow angle stay in degrees and the rest are
        // fractions of the frame or of the window.
        (EffectType::PictureInPicture, "anti_alias") => ParameterUnit::Pixels,
        (EffectType::PictureInPicture, "rotation" | "shadow_angle") => ParameterUnit::Degrees,
        (EffectType::InnerOuterKey, "foreground_point" | "background_point") => {
            ParameterUnit::Normalized
        }
        (EffectType::InnerOuterKey, "choke" | "feather") => ParameterUnit::Pixels,
        // Shape dimensions are pixels, its centre is normalized, rotation is
        // degrees, inner ratio is unitless and opacity values are percentages.
        (EffectType::Shape, "size" | "corner_radius" | "stroke_width") => ParameterUnit::Pixels,
        (EffectType::Shape, "position") => ParameterUnit::Normalized,
        (EffectType::Shape, "fill_opacity" | "opacity") => ParameterUnit::Percent,
        (EffectType::SolidComposite, "source_opacity" | "opacity") => ParameterUnit::Percent,
        (EffectType::Shape, "inner_ratio") => ParameterUnit::Unitless,
        (EffectType::Shape, "rotation") => ParameterUnit::Degrees,
        (EffectType::LumaKey, "threshold_levels" | "tolerance_levels") => ParameterUnit::Unitless,
        (EffectType::LumaKey, "edge_thin" | "edge_feather") => ParameterUnit::Pixels,
        // COL-01: the HDR white point carries nits, exposure carries stops and
        // the basic/creative/HSL-correction saturation rows are percentages; the
        // remaining Floats are plain numbers and the Bool/Color rows carry no
        // unit.
        (EffectType::LumetriColor, "basic_hdr_white") => ParameterUnit::Nits,
        (EffectType::LumetriColor, "exposure") => ParameterUnit::Stops,
        (
            EffectType::LumetriColor,
            "basic_saturation"
            | "look_intensity"
            | "creative_saturation"
            | "hsl_correction_saturation",
        ) => ParameterUnit::Percent,
        (EffectType::LumetriColor, _) => ParameterUnit::Unitless,
        _ => ParameterUnit::Unitless,
    }
}

fn builtin_parameter_id(effect_type: &EffectType, parameter: &str) -> ParameterId {
    effect_type.parameter_id(parameter).unwrap_or_else(|error| {
        panic!(
            "invalid built-in parameter ID for `{}` / `{parameter}`: {error}",
            effect_type.key()
        )
    })
}

fn builtin_effect_definition(effect_type: EffectType) -> EffectDefinition {
    authoring::definition(effect_type)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LumaKeyDialect {
    Legacy,
    Workbook,
}

/// Classify a Luma Key node by its stored stable parameter identities. Any
/// workbook property requires the complete five-property contract and cannot
/// be mixed with the retired legacy threshold/softness/invert bag.
pub(crate) fn luma_key_dialect(effect: &EffectNode) -> Result<LumaKeyDialect, String> {
    if effect.effect_type != EffectType::LumaKey {
        return Err("Luma Key dialect requested for another effect type".to_owned());
    }
    let workbook = [
        "key_type",
        "threshold_levels",
        "tolerance_levels",
        "edge_thin",
        "edge_feather",
    ]
    .map(|name| builtin_parameter_id(&EffectType::LumaKey, name));
    let legacy = ["threshold", "softness", "invert"]
        .map(|name| builtin_parameter_id(&EffectType::LumaKey, name));
    let mut workbook_present = 0usize;
    let mut legacy_present = 0usize;
    let mut unexpected = 0usize;
    for (_, property) in effect.properties.iter() {
        let id = property.descriptor.parameter_id();
        if workbook.contains(id) {
            workbook_present += 1;
        } else if legacy.contains(id) {
            legacy_present += 1;
        } else {
            unexpected += 1;
        }
    }
    if workbook_present == 0 {
        return Ok(LumaKeyDialect::Legacy);
    }
    if legacy_present != 0 {
        return Err(
            "Luma Key workbook properties must not be mixed with legacy threshold, softness or invert"
                .to_owned(),
        );
    }
    if workbook_present != workbook.len()
        || unexpected != 0
        || effect.properties.iter().count() != workbook.len()
    {
        return Err(
            "Luma Key workbook properties must be exactly key_type, threshold_levels, tolerance_levels, edge_thin and edge_feather"
                .to_owned(),
        );
    }
    Ok(LumaKeyDialect::Workbook)
}

/// Evaluate and validate the five workbook properties at the exact authored
/// graph time. Returns the prepared matte and the existing matte-feather radius.
pub(crate) fn luma_key_workbook_parameters(
    effect: &EffectNode,
    time: mondrian_core::TimelineTime,
) -> Result<(crate::LumaKeyMattePrepared, f32), String> {
    let value = |name: &str| {
        let id = builtin_parameter_id(&EffectType::LumaKey, name);
        effect
            .evaluate_parameter(&id, time)
            .ok_or_else(|| format!("Luma Key workbook {name} could not be evaluated"))
    };
    let key_type = match value("key_type")? {
        PropertyValue::Enum(key) => {
            crate::LumaKeyType::from_key(&key).map_err(|e| e.to_string())?
        }
        _ => return Err("Luma Key key_type must be an Enum property value".to_owned()),
    };
    let number = |name: &str| match value(name)? {
        PropertyValue::Float(number) => Ok(f64::from(number)),
        _ => Err(format!("Luma Key {name} must be a Float property value")),
    };
    let threshold = number("threshold_levels")?;
    let tolerance = number("tolerance_levels")?;
    let thin = number("edge_thin")?;
    let feather = number("edge_feather")?;
    if !feather.is_finite() || !(0.0..=100.0).contains(&feather) {
        return Err(format!(
            "invalid Luma Key edge_feather {feather}: expected a finite value in [0, 100]"
        ));
    }
    let prepared = crate::LumaKeyMattePrepared::new(key_type, threshold, tolerance, thin)
        .map_err(|error| error.to_string())?;
    Ok((prepared, feather as f32))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChromaKeyDialect {
    Legacy,
    Workbook,
}

/// Classify Chroma Key by the workbook-exclusive stable identities. The shared
/// color/similarity/blend descriptors intentionally keep their legacy names.
pub(crate) fn chroma_key_dialect(effect: &EffectNode) -> Result<ChromaKeyDialect, String> {
    if effect.effect_type != EffectType::ChromaKey {
        return Err("Chroma Key dialect requested for another effect type".to_owned());
    }
    let exclusive = ["threshold", "cutoff", "smoothing"]
        .map(|name| builtin_parameter_id(&EffectType::ChromaKey, name));
    let has_exclusive = effect
        .properties
        .iter()
        .any(|(_, property)| exclusive.contains(property.descriptor.parameter_id()));
    if !has_exclusive {
        return Ok(ChromaKeyDialect::Legacy);
    }
    let workbook = [
        "key_color",
        "similarity",
        "blend",
        "threshold",
        "cutoff",
        "smoothing",
    ]
    .map(|name| builtin_parameter_id(&EffectType::ChromaKey, name));
    let has_invert = effect
        .properties
        .iter()
        .any(|(_, property)| property.descriptor.parameter_id().as_str().ends_with(".invert"));
    if has_invert {
        return Err(
            "Chroma Key workbook properties must not be mixed with legacy invert".to_owned(),
        );
    }
    if effect.properties.iter().count() != workbook.len()
        || effect
            .properties
            .iter()
            .any(|(_, property)| !workbook.contains(property.descriptor.parameter_id()))
    {
        return Err(
            "Chroma Key workbook properties must be exactly key_color, similarity, blend, threshold, cutoff and smoothing"
                .to_owned(),
        );
    }
    for id in workbook {
        if !effect
            .properties
            .iter()
            .any(|(_, property)| property.descriptor.parameter_id() == &id)
        {
            return Err(
                "Chroma Key workbook properties must be exactly key_color, similarity, blend, threshold, cutoff and smoothing"
                    .to_owned(),
            );
        }
    }
    Ok(ChromaKeyDialect::Workbook)
}

/// Evaluate and validate the six workbook controls at the exact graph time.
pub(crate) fn chroma_key_workbook_parameters(
    effect: &EffectNode,
    time: mondrian_core::TimelineTime,
) -> Result<crate::PreparedChromaKeyWorkbook, String> {
    let value = |name: &str| {
        let id = builtin_parameter_id(&EffectType::ChromaKey, name);
        effect
            .evaluate_parameter(&id, time)
            .ok_or_else(|| format!("Chroma Key workbook {name} could not be evaluated"))
    };
    let color = match value("key_color")? {
        PropertyValue::Color(color) => color,
        _ => return Err("Chroma Key key_color must be a Color property value".to_owned()),
    };
    let number = |name: &str| match value(name)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(format!("Chroma Key {name} must be a Float property value")),
    };
    let similarity = number("similarity")?;
    let blend = number("blend")?;
    let threshold = number("threshold")?;
    let cutoff = number("cutoff")?;
    let smoothing = match value("smoothing")? {
        PropertyValue::Enum(key) => key,
        _ => return Err("Chroma Key smoothing must be an Enum property value".to_owned()),
    };
    crate::PreparedChromaKeyWorkbook::new(color, similarity, blend, threshold, cutoff, &smoothing)
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WhiteBalanceDialect {
    Legacy,
    Workbook,
}

pub(crate) fn white_balance_dialect(effect: &EffectNode) -> Result<WhiteBalanceDialect, String> {
    if effect.effect_type != EffectType::WhiteBalance {
        return Err("White Balance dialect requested for another effect type".to_owned());
    }
    let exclusive = ["strength", "sample_color"]
        .map(|name| builtin_parameter_id(&EffectType::WhiteBalance, name));
    if !effect
        .properties
        .iter()
        .any(|(_, property)| exclusive.contains(property.descriptor.parameter_id()))
    {
        return Ok(WhiteBalanceDialect::Legacy);
    }
    let workbook = ["temperature", "tint", "strength", "sample_color"]
        .map(|name| builtin_parameter_id(&EffectType::WhiteBalance, name));
    if effect.properties.iter().count() != workbook.len()
        || effect
            .properties
            .iter()
            .any(|(_, property)| !workbook.contains(property.descriptor.parameter_id()))
        || workbook.iter().any(|id| {
            !effect
                .properties
                .iter()
                .any(|(_, property)| property.descriptor.parameter_id() == id)
        })
    {
        return Err(
            "White Balance workbook properties must be exactly temperature, tint, strength and sample_color"
                .to_owned(),
        );
    }
    Ok(WhiteBalanceDialect::Workbook)
}

pub(crate) fn white_balance_workbook_parameters(
    effect: &EffectNode,
    context: &EffectEvalContext,
) -> Result<crate::WhiteBalanceWorkbookGrade, String> {
    let value = |name: &str| {
        let id = builtin_parameter_id(&EffectType::WhiteBalance, name);
        effect
            .evaluate_parameter(&id, context.time)
            .ok_or_else(|| format!("White Balance workbook {name} could not be evaluated"))
    };
    let number = |name: &str| match value(name)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(format!(
            "White Balance {name} must be a Float property value"
        )),
    };
    let temperature = number("temperature")?;
    let tint = number("tint")?;
    let strength = number("strength")?;
    let sample = match value("sample_color")? {
        PropertyValue::Color(color) => [color.r, color.g, color.b],
        _ => return Err("White Balance sample_color must be a Color property value".to_owned()),
    };
    crate::WhiteBalanceWorkbookGrade::new(
        temperature,
        tint,
        strength,
        sample,
        context.working_color_space,
    )
    .map_err(|error| error.to_string())
}

/// The structural Circle & Ellipse dialect selected from a stored bag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CircleEllipseDialect {
    /// The old ten-key bag: numeric edge width and lazy Contextual Slider.
    Legacy,
    /// The fresh eleven-key bag: radius_y, five-mode edge_mode and active
    /// Contextual Slider.
    V2,
}

/// Classifies a Circle & Ellipse bag by its keys, never by its magnitudes.
///
/// A bag with `radius_y` and `edge_mode` but no legacy `edge` is v2; a bag
/// with legacy `edge` but neither v2-only key is legacy. Any mixed or partial
/// bag is rejected so there is no silent migration or guess.
pub(crate) fn circle_ellipse_dialect(effect: &EffectNode) -> Result<CircleEllipseDialect, String> {
    if effect.effect_type != EffectType::CircleEllipse {
        return Err("Circle & Ellipse dialect requested for another effect type".to_owned());
    }
    let has = |name: &str| {
        let id = builtin_parameter_id(&EffectType::CircleEllipse, name);
        effect
            .properties
            .iter()
            .any(|(_, property)| property.descriptor.parameter_id() == &id)
    };
    let has_edge = has("edge");
    let has_radius_y = has("radius_y");
    let has_edge_mode = has("edge_mode");
    if has_edge && (has_radius_y || has_edge_mode) {
        return Err(
            "Circle & Ellipse bag mixes the legacy edge parameter with v2 radius_y/edge_mode"
                .to_owned(),
        );
    }
    if has_radius_y || has_edge_mode {
        if !(has_radius_y && has_edge_mode) {
            return Err("Circle & Ellipse v2 requires both radius_y and edge_mode".to_owned());
        }
        return Ok(CircleEllipseDialect::V2);
    }
    if has_edge {
        return Ok(CircleEllipseDialect::Legacy);
    }
    Err(
        "Circle & Ellipse properties must carry either the legacy edge bag or the full v2 bag"
            .to_owned(),
    )
}

/// Evaluates and strictly validates a v2 Circle & Ellipse node at `context.time`.
///
/// Every one of the eleven v2 controls must be present and have its declared
/// value type; the grade constructor then enforces finiteness, inclusive
/// ranges, the five enum keys, non-dissolve blending and radix canonicalisation.
pub(crate) fn circle_ellipse_v2_parameters(
    effect: &EffectNode,
    context: &EffectEvalContext,
) -> Result<crate::CircleEllipseV2Grade, String> {
    let value = |name: &str| {
        let id = builtin_parameter_id(&EffectType::CircleEllipse, name);
        effect
            .evaluate_parameter(&id, context.time)
            .ok_or_else(|| format!("Circle & Ellipse v2 {name} could not be evaluated"))
    };
    let number = |name: &str| match value(name)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(format!(
            "Circle & Ellipse v2 {name} must be a Float property value"
        )),
    };
    let center = match value("center")? {
        PropertyValue::Vec2(point) => [point.x, point.y],
        _ => return Err("Circle & Ellipse v2 center must be a Vec2 property value".to_owned()),
    };
    let edge_mode = match value("edge_mode")? {
        PropertyValue::Enum(key) => {
            crate::CircleEllipseEdgeMode::from_key(&key).ok_or_else(|| {
                format!("Circle & Ellipse v2 edge_mode {key} is not a declared option")
            })?
        }
        _ => {
            return Err("Circle & Ellipse v2 edge_mode must be an Enum property value".to_owned());
        }
    };
    let invert = match value("invert")? {
        PropertyValue::Bool(value) => value,
        _ => return Err("Circle & Ellipse v2 invert must be a Bool property value".to_owned()),
    };
    let color = match value("color")? {
        PropertyValue::Color(color) => [color.r, color.g, color.b],
        _ => return Err("Circle & Ellipse v2 color must be a Color property value".to_owned()),
    };
    let blend_mode = match value("blend_mode")? {
        PropertyValue::Enum(key) => {
            crate::fractal_noise::blend_mode_from_key(&key).ok_or_else(|| {
                format!("Circle & Ellipse v2 blend_mode {key} is not a declared option")
            })?
        }
        _ => {
            return Err("Circle & Ellipse v2 blend_mode must be an Enum property value".to_owned());
        }
    };
    crate::CircleEllipseV2Grade::new(
        center,
        number("radius")?,
        number("radius_y")?,
        edge_mode,
        number("context_slider")?,
        number("feather_outer")?,
        number("feather_inner")?,
        invert,
        color,
        number("opacity")?,
        blend_mode,
    )
    .map_err(|error| error.to_string())
}

fn builtin_effect_execution_contract(effect_type: &EffectType) -> EffectExecutionContract {
    use crate::{
        EffectDeterminism, EffectExecutionModes, EffectRoiPropagation, EffectStateModel,
        EffectTemporalInputExtent,
    };

    let cpu_linear = EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    };
    match effect_type {
        EffectType::BasicCorrection
        | EffectType::WhiteBalance
        | EffectType::HdrGrading
        | EffectType::AscCdl
        | EffectType::Curves
        | EffectType::GamutCompression
        | EffectType::HighlightRecovery
        | EffectType::Vignette => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        // The legacy four-key dialect narrows to PixelLocal. FullFrame covers
        // the secondary refinement in three-way grading on both backends.
        EffectType::ColorWheel => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        // Qualifier is an additive dialect family: legacy 19-key nodes keep a
        // CPU+GPU Expand{input_halo} contract, while fresh 41/39-key HSL Keyer
        // nodes emit `QualifierKeyer` (CPU+GPU Float32, FullFrame). The definition
        // envelope is the union, and per-node dialect narrowing in the compiled
        // stage binding preserves the old legacy contract and GPU admission.
        EffectType::Qualifier => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        // Only zoom needs full-frame access. Both hard and feathered cuts are pixel-local.
        EffectType::Crop => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Grain => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            determinism: EffectDeterminism::FrameSeeded,
            ..cpu_linear
        },
        EffectType::Lut3D => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            resource_lifetime: EffectResourceLifetime::PreparedProgram,
            ..cpu_linear
        },
        EffectType::GaussianBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: finite_kernel_roi_contract(
                GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f32,
            ),
            ..cpu_linear
        },
        EffectType::Sharpen => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: finite_kernel_roi_contract(SHARPEN_BLUR_RADIUS_PIXELS),
            ..cpu_linear
        },
        EffectType::ChromaticAberration => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::LumaKey => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: 0,
                vertical_pixels: 0,
            },
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::ChromaKey => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The six-control workbook dialect may append the existing matte
            // feather box blur, whose halo is wider than legacy PixelLocal.
            // Per-instance dialect narrowing preserves the old contract for
            // four-key nodes and returns the emitted requirements for workbook
            // nodes.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::External(_) => EffectExecutionContract {
            execution_modes: EffectExecutionModes::NONE,
            ..cpu_linear
        },
        EffectType::HueSaturationLightness => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Invert => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::BoxBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The authored radius can exceed any bounded expansion, so the
            // definition-level envelope is a full-frame input. The graph
            // planner still narrows it per instance from the authored radius.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::FindEdges => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::FIND_EDGES_HALO_PIXELS,
                vertical_pixels: crate::FIND_EDGES_HALO_PIXELS,
            },
            ..cpu_linear
        },
        EffectType::Posterize => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Tint => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Vibrance => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Tritone => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::RadialBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Split => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::LinearColorKey => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Extract => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::BrightnessContrast => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Levels => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Ramp => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::VectorMotion | EffectType::Transform => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::CornerPin => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::TurbulentDisplace => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Deband => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Glow => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::FractalNoise => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Keylight => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::MatteRefine => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Echo => EffectExecutionContract {
            // GPU Float32 is admitted only through the finite temporal device
            // executor, which supplies the cross-time edge of every tap. A
            // single-frame GPU plan still refuses `TemporalFrameBlend`, so this
            // admission never turns a history read into a current-frame read.
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::Timewarp | EffectType::PosterizeTime => EffectExecutionContract {
            // The held instant is a cross-time read, so the same admission rule
            // as Echo applies: GPU Float32 only through the finite temporal
            // device executor, which supplies the sampled instant. The base
            // extent stays unbounded and is narrowed per instance to the
            // authored step, because the finite executor refuses an unbounded
            // primary temporal extent.
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::Arithmetic => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::LeaveColor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::ChangeToColor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::BroadcastSafe => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::HdrToneMapping => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::RemoveColorMatting => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // One sample in, one sample out: the grade never reads a neighbour,
            // so the contract keeps the pixel-local ROI default.
            ..cpu_linear
        },
        EffectType::PhotoFilter => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // A point multiply, so the pixel-local ROI default is exact; the
            // preserve-luminosity rescale reads the same sample only.
            ..cpu_linear
        },
        EffectType::JpegDamage => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // One sample in, one sample out; the position is read-only geometry,
            // so the pixel-local ROI default is exact.
            ..cpu_linear
        },
        EffectType::Colorama => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // One sample in, one sample out: the phase, palette, match and matte
            // all read the current sample only, so the ROI stays pixel-local.
            ..cpu_linear
        },
        EffectType::Blend | EffectType::Calculations | EffectType::SetChannels => {
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                // Both inputs are sampled at the same output coordinate, so the
                // pixel-local ROI default stays exact.
                topology: EffectGraphTopology::GeneralDag,
                ..cpu_linear
            }
        }
        EffectType::AnaglyphStereo => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Pair and shift modes sample source positions other than the output
            // pixel, including outside a cropped input, so the whole frame is required.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::CompoundArithmetic => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The operator reads one sample of each input at the same output
            // coordinate, so the pixel-local ROI default stays exact.
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::CompoundBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The radius reaches up to `max_blur` pixels into the frame, so the
            // definition-level envelope cannot narrow the input to a tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::Texturize => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The texture is sampled on its own grid, so the differencing
            // reaches one texel and the tiled placement can wrap anywhere.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::PictureInPicture => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The window resamples the whole frame at an arbitrary offset, so the
            // definition-level envelope cannot narrow the input to a tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::InnerOuterKey => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The estimate samples the frame at an authored point, so the
            // definition-level envelope cannot narrow the input to a tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::LinearChain,
            ..cpu_linear
        },
        EffectType::SolidComposite | EffectType::Shape => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The generator decides each output pixel from its own coordinates,
            // so the definition-level envelope stays pixel-local.
            ..cpu_linear
        },
        EffectType::ChannelCombiner | EffectType::SetMatte => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Both inputs are sampled at the same output coordinate.
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::TimeDisplacement | EffectType::CleanPlate => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::ObjectRemoval => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::DifferenceMatte
        | EffectType::DisplacementMap
        | EffectType::VectorBlur
        | EffectType::CameraLensBlur
        | EffectType::DepthMatte
        | EffectType::IdMatte
        | EffectType::MultiIdMatte
        | EffectType::ChannelExtract
        | EffectType::AmbientOcclusion
        | EffectType::WaveWorld
        | EffectType::Fog3D
        | EffectType::DepthBlur
        | EffectType::FieldDepth
        | EffectType::EnvironmentMap
        | EffectType::SurfaceMap
        | EffectType::LightingEffects
        | EffectType::Glass
        | EffectType::Caustics
        | EffectType::CardDance
        | EffectType::Shatter
        | EffectType::Foam
        | EffectType::VideoCollage => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::Choker => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The alpha morphology reads the whole frame, so the definition-level
            // envelope cannot narrow the input to a pixel-local tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::TestSignals => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::FourColorGradient => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Checkerboard => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::CellPattern => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Fractal => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Grid => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::CircleEllipse => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::ParticleSystem | EffectType::WriteOn | EffectType::RadioWaves => {
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                ..cpu_linear
            }
        }
        EffectType::Stabilizer
        | EffectType::PointTracker
        | EffectType::PlanarTracker
        | EffectType::AutoReframe
        | EffectType::RollingShutterRepair
        | EffectType::CameraTracker
        | EffectType::SphericalStabilizer => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::MaskPathStroke | EffectType::Scribble => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Brush coverage depends on authored geometry, not neighboring source pixels.
            ..cpu_linear
        },
        EffectType::Vegas => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            // A bound input is an auxiliary picture layer, not a mask.
            topology: EffectGraphTopology::GeneralDag,
            // Pixel-square boundary tracing depends on the complete scalar raster.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Stroke => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The band is centred on a contour the kernel has to find by
            // scanning the whole frame, so the definition-level envelope
            // cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Fill => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::ColorBalance => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Minimax => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The morphology window can be as wide as the frame, so the
            // definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::SpillSuppressor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::ChannelBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // A blur window can be as wide as the frame, so the definition-level
            // envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Median => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // A median window can be as wide as the frame, so the
            // definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::DustScratches => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The repair window can be as wide as the frame and the dedicated
            // spatial pass writes a whole-frame destination, so the
            // definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::KeyCleaner => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The erosion window reaches 250 pixels in every direction and the
            // dedicated spatial pass writes a whole-frame destination, so the
            // definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::BilateralBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::SmartBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The radius reaches 100 pixels in every direction and the gate
            // reads the source frame during both passes, so the definition-level
            // envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Deinterlace => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The tap window reaches four retained rows out in both directions,
            // so the definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Watercolor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The window reaches up to four pixels out in every direction, so
            // the definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Scanlines => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The band pattern reads only the pixel's own frame coordinate, so
            // every output pixel depends on exactly one input pixel.
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..cpu_linear
        },
        EffectType::Abstraction => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The blur window and the edge gradient reach a bounded halo of
            // radius plus one, so the definition-level envelope is the frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Cartoon => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The shade pre-blur and the ink edge pass reach a bounded halo of
            // the detail radius plus the edge width, so the definition-level
            // envelope is the whole frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::LightLeak => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The leak reads the pixel's own frame coordinate, its coverage and
            // the frame seed; no neighbour or history enters the result.
            determinism: EffectDeterminism::FrameSeeded,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..cpu_linear
        },
        EffectType::Highlight => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The streak ray samples neighbours up to its own length away and
            // the spatial pass writes a whole-frame destination, so the input
            // tile cannot be narrowed; each frame is computed from its source.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::ColorDifferenceKey => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The matte is an algebraic function of the pixel's own colour, so
            // no neighbour or history enters the result.
            ..cpu_linear
        },
        EffectType::CineonConverter => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Each channel is remapped from its own code value, so no neighbour
            // or history enters the result.
            ..cpu_linear
        },
        EffectType::ChromaticAdaptation => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The matrix works on one pixel at a time, so no neighbour or
            // history enters the result.
            ..cpu_linear
        },
        EffectType::StarBurst => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Every star is decided from the pixel position and the lattice
            // hash, so no neighbour or history enters the result.
            ..cpu_linear
        },
        EffectType::OcioColorSpaceTransform | EffectType::ColorProfileConverter => {
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                resource_lifetime: EffectResourceLifetime::PreparedProgram,
                ..cpu_linear
            }
        }
        EffectType::ColorSpaceTransform => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Every output channel is a function of the same input pixel, the
            // authored spaces and the mapping settings.
            ..cpu_linear
        },
        EffectType::AcesTransform => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Every output channel is a function of the same input pixel, the
            // authored ACES version, transforms and tone controls.
            ..cpu_linear
        },
        EffectType::LightSweep => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The beam is evaluated from the same pixel, the authored geometry
            // and intensities, so no neighbour or history enters the result.
            ..cpu_linear
        },
        EffectType::Beam => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The beam is evaluated from the same pixel, its authored endpoints
            // and its controls, so no neighbour or history enters the result.
            ..cpu_linear
        },
        EffectType::Strobe => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The flash is evaluated from the same pixel and the authored
            // controls, so no neighbour or history enters the result.
            ..cpu_linear
        },
        EffectType::RadialShadow => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Each output samples the source at a point projected towards the
            // light and, once softness is authored, a disc around it, so an
            // input tile cannot be narrowed; the result is still a pure
            // function of the current frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::FilmLook => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The grain, the halation bloom and the glow read a fixed 13-pixel
            // halo, so an input tile grows by that fixed envelope; the result
            // is a pure function of the current frame and its seed.
            roi_propagation: EffectRoiPropagation::PixelLocal,
            ..cpu_linear
        },
        EffectType::LightRays | EffectType::ZoomBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Each output walks a ray away from the centre, so the furthest tap
            // can land anywhere up to the frame diagonal; an input tile cannot
            // be narrowed, though the result is still a pure function of the
            // current frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Paint
        | EffectType::Liquify
        | EffectType::FilmDamage
        | EffectType::AdvancedLightning
        | EffectType::DeadPixelFixer => {
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                // These passes derive their geometry from the full source raster.
                roi_propagation: EffectRoiPropagation::FullFrame,
                ..cpu_linear
            }
        }
        EffectType::PageTurn => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Every output can sample the folded half of the frame, the lifted
            // back page or the far side of the fold, so an input tile cannot be
            // narrowed; the result is still a pure function of the current
            // frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::ChromaticAberrationRemoval => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The optical centre and reference radius use the full source grid.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Basic3D
        | EffectType::CameraView
        | EffectType::BlankingFill
        | EffectType::GrowBounds
        | EffectType::Smear
        | EffectType::Reshape
        | EffectType::VrConverter
        | EffectType::DetailPreservingUpscale => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::SelectiveColor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The effect reads the whole sample to resolve ink, and the
            // dedicated spatial pass writes a whole-frame destination, so the
            // definition-level envelope cannot narrow the input tile.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::ColorOffset => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Equalize => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Equalization histograms and applies over the complete raster.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::AutoCorrect => EffectExecutionContract {
            // Auto Correct histograms and applies over the complete raster. The
            // static definition floor is unbounded because a temporal-capable
            // instance specialises its finite symmetric owner-duration span in
            // prepared.rs, while a static instance narrows to CURRENT_FRAME.
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::PaintBucket => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // The flood fill reads the complete raster before writing any pixel.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::PixelPolly => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Tiles can leave and re-enter the frame, so the complete raster is a dependency.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::BallAction => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Every cell mean and every ball's coverage is derived from the whole frame.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Plasma => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // A generator synthesizes every output pixel and reads no input image.
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Bulge => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Flip => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Ripple => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::WaveWarp => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::LensDistortion => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::LensFlare => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::PolarCoordinates => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Mirror => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Convolution => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::CONVOLUTION_HALO_PIXELS,
                vertical_pixels: crate::CONVOLUTION_HALO_PIXELS,
            },
            ..cpu_linear
        },
        EffectType::Offset => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Noise => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::Spherize => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Magnify => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Dent => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Warp => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::GridWarp => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::BezierWarp => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::VrRotateSphere => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::VrSphereToPlane => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::VrProject2D => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::WireRemoval => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::RoughenEdges => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::EyedropperFill => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Twirl => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Mosaic => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Kaleidoscope => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Scatter => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::BrushStrokes => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Bevel => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::BEVEL_HALO_PIXELS,
                vertical_pixels: crate::BEVEL_HALO_PIXELS,
            },
            ..cpu_linear
        },
        EffectType::MotionTile => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Threshold => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::ColorEmboss => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::COLOR_EMBOSS_HALO_PIXELS,
                vertical_pixels: crate::COLOR_EMBOSS_HALO_PIXELS,
            },
            ..cpu_linear
        },
        EffectType::Emboss => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::EMBOSS_HALO_PIXELS,
                vertical_pixels: crate::EMBOSS_HALO_PIXELS,
            },
            ..cpu_linear
        },
        EffectType::DropShadow => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::ChannelMixer => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::DirectionalBlur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::Expand {
                horizontal_pixels: crate::directional_blur::MAX_HALO,
                vertical_pixels: crate::directional_blur::MAX_HALO,
            },
            ..cpu_linear
        },
        EffectType::ShiftChannels => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::BlackAndWhite => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::HueSaturation => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::UnsharpMask => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            // Same bounded-expansion envelope as the Gaussian blur it compares
            // against; the radius parameter is capped at 500 pixels.
            roi_propagation: finite_kernel_roi_contract(
                crate::unsharp_mask::UNSHARP_MASK_AUTHOR_MAX_RADIUS_PIXELS,
            ),
            ..cpu_linear
        },
        EffectType::Denoise => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
        EffectType::MotionBlur | EffectType::MotionDeblur => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::Deflicker => EffectExecutionContract {
            // The finite per-instance extent comes from the Deflicker node's
            // reference offset and owner history span. The static Definition
            // contract keeps the same unbounded floor as Echo so a sampled
            // evaluation can preserve identical stage contracts.
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::SimpleWireRemoval => EffectExecutionContract {
            // Preparation narrows this floor to the current frame or an
            // owner-bounded envelope for the Frame Offset style.
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            temporal_input: EffectTemporalInputExtent::UNBOUNDED,
            roi_propagation: EffectRoiPropagation::FullFrame,
            ..cpu_linear
        },
        EffectType::ColorCompressor | EffectType::GamutMapping => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            ..cpu_linear
        },
        EffectType::LumetriColor => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
            roi_propagation: EffectRoiPropagation::FullFrame,
            topology: EffectGraphTopology::GeneralDag,
            ..cpu_linear
        },
    }
}

fn finite_kernel_roi_contract(radius: f32) -> EffectRoiPropagation {
    let Some(halo) = crate::adjustment::gaussian_blur_input_halo(radius) else {
        return EffectRoiPropagation::FullFrame;
    };
    EffectRoiPropagation::Expand { horizontal_pixels: halo, vertical_pixels: halo }
}

fn blanking_fill_graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let id = |field| builtin_parameter_id(kind, field);
    let number_ids = [
        "source_zoom",
        "expand",
        "aspect",
        "blend_edges",
        "background_blur",
        "fade",
        "shadow_strength",
        "shadow_angle",
        "shadow_distance",
        "shadow_blur",
    ]
    .map(id);
    let crop = ["crop_left", "crop_top", "crop_right", "crop_bottom"].map(id);
    let stretch = [
        "stretch_left",
        "stretch_top",
        "stretch_right",
        "stretch_bottom",
    ]
    .map(id);
    let crop_split = ["split_lr", "split_tb"].map(id);
    let stretch_split = ["stretch_split_lr", "stretch_split_tb"].map(id);
    let center = id("center");
    let mode = id("zoom_mode");
    let fade_color = id("fade_color");
    let shadow_color = id("shadow_color");
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let read = |id: &ParameterId| effect.evaluate_parameter(id, context.time);
        let number = |id: &ParameterId, default| match read(id) {
            Some(PropertyValue::Float(value)) => Ok(value),
            Some(PropertyValue::Int(value)) => Ok(value as f32),
            Some(_) => Err(invalid(format!("{} must be a number", id.as_str()))),
            None => Ok(default),
        };
        let boolean = |id: &ParameterId, default| match read(id) {
            Some(PropertyValue::Bool(value)) => Ok(value),
            Some(_) => Err(invalid(format!("{} must be a boolean", id.as_str()))),
            None => Ok(default),
        };
        let color = |id: &ParameterId, default| match read(id) {
            Some(PropertyValue::Color(value)) => Ok([value.r, value.g, value.b, value.a]),
            Some(_) => Err(invalid(format!("{} must be a color", id.as_str()))),
            None => Ok(default),
        };
        let mut p = crate::BlankingFillParameters::default();
        for (value, id) in [
            &mut p.source_zoom,
            &mut p.expand,
            &mut p.aspect,
            &mut p.blend_edges,
            &mut p.background_blur,
            &mut p.fade,
            &mut p.shadow_strength,
            &mut p.shadow_angle,
            &mut p.shadow_distance,
            &mut p.shadow_blur,
        ]
        .into_iter()
        .zip(&number_ids)
        {
            *value = number(id, *value)?;
        }
        for (value, id) in p.crop.iter_mut().zip(&crop).chain(p.stretch.iter_mut().zip(&stretch)) {
            *value = number(id, *value)?;
        }
        for (value, id) in p
            .crop_split
            .iter_mut()
            .zip(&crop_split)
            .chain(p.stretch_split.iter_mut().zip(&stretch_split))
        {
            *value = boolean(id, *value)?;
        }
        p.center = boolean(&center, p.center)?;
        p.fade_color = color(&fade_color, p.fade_color)?;
        p.shadow_color = color(&shadow_color, p.shadow_color)?;
        if let Some(value) = read(&mode) {
            let PropertyValue::Enum(key) = value else {
                return Err(invalid("zoom_mode must be a menu value".into()));
            };
            p.mode = crate::BlankingFillMode::from_key(&key)
                .ok_or_else(|| invalid(format!("unknown zoom_mode `{key}`")))?;
        }
        let grade = crate::BlankingFillGrade::new(p).map_err(|error| invalid(error.to_string()))?;
        if !grade.is_identity() {
            graph.append_unary(EffectRenderOp::BlankingFill { grade });
        }
        Ok(())
    })
}

fn builtin_display_name(effect_type: &EffectType) -> &str {
    // Historical library names that differ from the project fallback labels.
    match effect_type {
        EffectType::Lut3D => "LUT",
        EffectType::Qualifier => "HSL / 3D Qualifier",
        EffectType::HueSaturationLightness => "HSL",
        EffectType::GaussianBlur => "模糊",
        EffectType::LumaKey => "亮度键",
        EffectType::External(_) => "外部效果",
        kind => kind.display_name(),
    }
}

fn hdr_zone_display_name(zone: crate::HdrGradingZone) -> &'static str {
    match zone {
        crate::HdrGradingZone::Blacks => "Blacks",
        crate::HdrGradingZone::Dark => "Dark",
        crate::HdrGradingZone::Shadows => "Shadows",
        crate::HdrGradingZone::Light => "Light",
        crate::HdrGradingZone::Highlights => "Highlights",
        crate::HdrGradingZone::Specular => "Specular",
    }
}

// EffectType methods (key, from_key, display_name, etc.) are now in mondrian_core::effect_data

/// Registry-aware display name — prefers the registered definition's display_name over the static fallback.
pub fn effect_display_name(effect_type: &EffectType) -> String {
    if let Some(definition) = effect_definition(effect_type) {
        return definition.display_name().to_string();
    }
    if let EffectType::External(key) = effect_type {
        return key.clone();
    }
    effect_type.display_name().to_string()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod image_scale_requirement_tests {
    use super::*;
    use crate::{
        EffectAlphaContract, EffectExecutionModes, EffectFloatProcessorFactory,
        EffectFloatProcessorInputRole, EffectFloatProcessorInstance,
        EffectFloatProcessorPreparation, EffectFloatProcessorSizing, EffectFloatProcessorStorage,
        EffectImageScaleRequirement, EffectProcessorControl,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    #[derive(Debug)]
    struct Factory {
        role: EffectFloatProcessorInputRole,
        transition_owner: AtomicBool,
        unit: AtomicBool,
        source_service: AtomicBool,
        storage_calls: AtomicUsize,
        prepare_calls: AtomicUsize,
    }

    impl Factory {
        fn new(role: EffectFloatProcessorInputRole, unit: bool) -> Arc<Self> {
            Arc::new(Self {
                role,
                transition_owner: AtomicBool::new(false),
                unit: AtomicBool::new(unit),
                source_service: AtomicBool::new(false),
                storage_calls: AtomicUsize::new(0),
                prepare_calls: AtomicUsize::new(0),
            })
        }
    }

    impl EffectFloatProcessorFactory for Factory {
        fn occurrence_kind(&self) -> crate::EffectProcessorOccurrenceKind {
            if self.transition_owner.load(Ordering::SeqCst) {
                crate::EffectProcessorOccurrenceKind::VideoTransition
            } else {
                crate::EffectProcessorOccurrenceKind::Effect
            }
        }
        fn requires_input_service(&self) -> bool {
            self.source_service.load(Ordering::SeqCst)
        }
        fn input_role(&self) -> EffectFloatProcessorInputRole {
            self.role
        }
        fn image_scale_requirement(&self) -> EffectImageScaleRequirement {
            if self.unit.load(Ordering::SeqCst) {
                EffectImageScaleRequirement::Unit
            } else {
                EffectImageScaleRequirement::Any
            }
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            if self.role == EffectFloatProcessorInputRole::NoImage {
                EffectAlphaContract::SOURCE_FLOAT
            } else {
                EffectAlphaContract::IDENTITY
            }
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(
            &self,
            _: EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
            self.storage_calls.fetch_add(1, Ordering::SeqCst);
            EffectFloatProcessorStorage::new(0, 0)
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            _: &mut EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
            self.prepare_calls.fetch_add(1, Ordering::SeqCst);
            panic!("snapshot rejection must happen before prepare")
        }
    }

    fn binding(factory: Arc<Factory>) -> CustomEffectProcessorBinding {
        CustomEffectProcessorBinding {
            alpha_contract: factory.alpha_contract(),
            input_role: factory.input_role(),
            image_scale_requirement: factory.image_scale_requirement(),
            requires_input_service: factory.requires_input_service(),
            supports_image_layout: factory.supports_image_layout(),
            supports_image_output: factory.supports_image_output(),
            supports_interactive_preview: factory.supports_interactive_preview(),
            permits_independent_cpu_owners: factory.permits_independent_cpu_owners(),
            revision: NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
            processor: CustomEffectProcessor::Float32Factory(factory),
            runtime_owner: None,
            occurrence_id: Some(EffectId::new().into()),
            named_inputs: None,
            project_geometry: None,
            binary_parameters: None,
        }
    }

    fn op(binding: CustomEffectProcessorBinding) -> EffectRenderOp {
        EffectRenderOp::Custom {
            key: "test.image-scale".to_owned(),
            params: serde_json::json!({}),
            cache_key: Some("same-implementation".to_owned()),
            cache_policy: EffectCachePolicy::Uncacheable,
            processor: Some(binding),
        }
    }

    #[test]
    fn clip_binding_rejects_transition_recipe_before_storage_or_prepare() {
        let factory = Factory::new(EffectFloatProcessorInputRole::SingleImage, false);
        let binding = binding(factory.clone());
        assert!(binding.factory_contract_matches());
        factory.transition_owner.store(true, Ordering::SeqCst);
        assert!(!binding.factory_contract_matches());
        assert!(crate::processor_residency::frame_processor_charge(
            &op(binding),
            1,
            1,
            std::num::NonZeroUsize::MIN
        )
        .is_err());
        assert_eq!(factory.storage_calls.load(Ordering::SeqCst), 0);
        assert_eq!(factory.prepare_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn frozen_image_scale_changes_complete_and_subtree_identity_without_revision_change() {
        let factory = Factory::new(EffectFloatProcessorInputRole::SingleImage, false);
        let any = binding(factory.clone());
        let any_graph =
            crate::compile_reference_effect_graph(&EffectRenderPlan { ops: vec![op(any.clone())] })
                .unwrap();
        factory.unit.store(true, Ordering::SeqCst);
        let mut unit = any.clone();
        unit.image_scale_requirement = EffectImageScaleRequirement::Unit;
        let unit_graph = crate::compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![op(unit.clone())],
        })
        .unwrap();
        assert_eq!(
            any.revision(),
            unit.revision(),
            "isolate the capability identity field"
        );
        assert_eq!(
            any_graph.image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
        assert_eq!(
            unit_graph.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        assert_ne!(
            any_graph.semantic_fingerprint(),
            unit_graph.semantic_fingerprint()
        );
        let output = any_graph.graph().output.unwrap();
        assert_ne!(
            any_graph.node_profiles()[&output].subtree_signature,
            unit_graph.node_profiles()[&output].subtree_signature
        );
        let owned = unit.with_runtime_owner("test.image-scale", EffectId::new(), 1, None, None);
        assert_eq!(
            owned.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        assert!(owned.factory_contract_matches());
        let literal = CustomEffectProcessorBinding::new(Arc::new(|_, _, _, _, _| Ok(())));
        let literal_f32 = CustomEffectProcessorBinding::new_f32(Arc::new(|_, _, _| Ok(())));
        assert_eq!(
            literal.image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
        assert_eq!(
            literal_f32.image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
    }

    #[test]
    fn frozen_source_service_changes_identity_and_disables_incomplete_output_caching() {
        let factory = Factory::new(EffectFloatProcessorInputRole::SingleImage, false);
        let plain = binding(factory.clone());
        let mut plain_op = op(plain.clone());
        if let EffectRenderOp::Custom { cache_policy, .. } = &mut plain_op {
            *cache_policy = EffectCachePolicy::Deterministic;
        }
        assert_eq!(plain_op.cache_policy(), EffectCachePolicy::Deterministic);
        let plain_graph =
            crate::compile_reference_effect_graph(&EffectRenderPlan { ops: vec![plain_op] })
                .unwrap();
        factory.source_service.store(true, Ordering::SeqCst);
        assert!(
            !plain.factory_contract_matches(),
            "provider cannot mutate a sealed contract"
        );
        let mut source = plain.clone();
        source.requires_input_service = true;
        assert_eq!(plain.revision(), source.revision());
        assert!(source.factory_contract_matches());
        let mut source_op = op(source.clone());
        if let EffectRenderOp::Custom { cache_policy, .. } = &mut source_op {
            *cache_policy = EffectCachePolicy::Deterministic;
        }
        assert_eq!(source_op.cache_policy(), EffectCachePolicy::Uncacheable);
        let source_graph =
            crate::compile_reference_effect_graph(&EffectRenderPlan { ops: vec![source_op] })
                .unwrap();
        assert_ne!(
            plain_graph.semantic_fingerprint(),
            source_graph.semantic_fingerprint()
        );
        let output = plain_graph.graph().output.unwrap();
        assert_ne!(
            plain_graph.node_profiles()[&output].subtree_signature,
            source_graph.node_profiles()[&output].subtree_signature
        );
        let owned =
            source.with_runtime_owner("test.source-service", EffectId::new(), 1, None, None);
        assert!(owned.requires_input_service());
        assert!(owned.factory_contract_matches());
    }

    #[test]
    fn source_service_requirement_is_owned_by_reachable_prepared_definition_inputs() {
        let key = format!("test.source-service.{}", EffectId::new());
        let factory = Factory::new(EffectFloatProcessorInputRole::SingleImage, false);
        factory.source_service.store(true, Ordering::SeqCst);
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Source service",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Deterministic,
                factory,
            ),
        )
        .unwrap();
        let mut effect = instantiate_effect_node(EffectType::External(key)).unwrap();
        let active = crate::PreparedEffectProgram::prepare(
            &[effect.clone()],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
        assert!(active.requires_processor_input_service());
        effect.is_enabled = false;
        let disabled =
            crate::PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .unwrap()
                .evaluate(TimelineTime::ZERO)
                .unwrap();
        assert!(!disabled.requires_processor_input_service());
    }

    #[test]
    fn image_scale_aggregation_uses_reachable_nodes_including_no_image_providers() {
        let unit = binding(Factory::new(
            EffectFloatProcessorInputRole::SingleImage,
            true,
        ));
        let mut dead = EffectGraphBuilderState::new();
        dead.add_unary_from(dead.source(), op(unit.clone()));
        let dead = crate::compile_reference_render_graph(dead.finish()).unwrap();
        assert_eq!(
            dead.image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
        let mut reachable = EffectGraphBuilderState::new();
        reachable.append_unary(op(unit));
        let reachable = crate::compile_reference_render_graph(reachable.finish()).unwrap();
        assert_eq!(
            reachable.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        let mut source = EffectGraphBuilderState::new();
        source.append_custom_source(op(binding(Factory::new(
            EffectFloatProcessorInputRole::NoImage,
            true,
        ))));
        let source = crate::compile_reference_render_graph(source.finish()).unwrap();
        assert_eq!(
            source.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        assert!(source
            .graph()
            .nodes
            .iter()
            .any(|node| matches!(node.kind, crate::EffectGraphNodeKind::CustomSource { .. })));
    }

    #[test]
    fn disabled_registered_unit_provider_does_not_constrain_compiled_graph() {
        let key = format!("test.disabled-scale.{}", EffectId::new());
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Unit source",
                PropertyBag::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: crate::EffectDeterminism::Nondeterministic,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_custom_float_processor_factory(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                EffectCachePolicy::Uncacheable,
                Factory::new(EffectFloatProcessorInputRole::NoImage, true),
            ),
        )
        .unwrap();
        let mut effect = instantiate_effect_node(EffectType::External(key)).unwrap();
        let active = compile_clip_effect_graph(
            &[effect.clone()],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert_eq!(
            active.image_scale_requirement(),
            EffectImageScaleRequirement::Unit
        );
        effect.is_enabled = false;
        let disabled = compile_clip_effect_graph(
            &[effect],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        assert!(disabled.graph().is_identity());
        assert_eq!(
            disabled.image_scale_requirement(),
            EffectImageScaleRequirement::Any
        );
    }

    #[test]
    fn provider_scale_drift_is_rejected_before_sizing_prepare_or_pixel_mutation() {
        let factory = Factory::new(EffectFloatProcessorInputRole::SingleImage, false);
        let operation = op(binding(factory.clone()));
        let plan = EffectRenderPlan { ops: vec![operation.clone()] };
        let graph = crate::compile_reference_effect_graph(&plan).unwrap();
        let topology = crate::prepare_effect_graph_topology(graph.graph()).unwrap();
        factory.unit.store(true, Ordering::SeqCst);
        assert_eq!(
            graph.image_scale_requirement(),
            EffectImageScaleRequirement::Any,
            "a compiled requirement never reads mutable provider state"
        );
        assert!(crate::compile_reference_effect_graph(&plan).is_none());
        assert!(topology.bind(graph.graph().clone()).is_none());
        assert!(matches!(
            crate::processor_residency::frame_processor_charge(
                &operation,
                1,
                1,
                std::num::NonZeroUsize::MIN
            ),
            Err(crate::EffectExecutionError::CustomProcessorUnavailable { .. })
        ));
        let mut pixels = crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, 0.5, 0.75, 1.0]],
        )
        .unwrap();
        assert!(matches!(
            crate::adjustment::apply_custom_render_op_f32(
                &mut pixels,
                &operation,
                0,
                None,
                0,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(crate::EffectExecutionError::CustomProcessorUnavailable { .. })
        ));
        assert_eq!(pixels.pixels(), &[[0.25, 0.5, 0.75, 1.0]]);
        assert_eq!(factory.storage_calls.load(Ordering::SeqCst), 0);
        assert_eq!(factory.prepare_calls.load(Ordering::SeqCst), 0);
        factory.unit.store(false, Ordering::SeqCst);
        let restored = topology.bind(graph.graph().clone()).unwrap();
        assert_eq!(
            restored.semantic_fingerprint(),
            graph.semantic_fingerprint()
        );
    }
}

#[cfg(test)]
mod gaussian_blur_render_tests {
    use super::*;
    use crate::graph::EffectGraphNodeKind;
    use mondrian_core::{
        automation::{PropertyHost, PropertyMutation, PropertyValue},
        TimelineTime, WorkingColorSpace,
    };

    const TEST_WORKING_SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::new(frame, 25).expect("valid test time")
    }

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

    fn gaussian_blur_for_test(
        radius: f32,
        direction: Option<&str>,
        repeat_edge_pixels: Option<f32>,
    ) -> EffectNode {
        let mut effect =
            instantiate_effect_node(EffectType::GaussianBlur).expect("registered Gaussian blur");
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: EffectType::GaussianBlur.property_path("radius"),
                value: PropertyValue::Float(radius),
            })
            .expect("valid radius");
        if let Some(direction) = direction {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::GaussianBlur.property_path("direction"),
                    value: PropertyValue::Enum(direction.to_owned()),
                })
                .expect("valid direction");
        }
        if let Some(repeat_edge_pixels) = repeat_edge_pixels {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::GaussianBlur.property_path("repeat_edge_pixels"),
                    value: PropertyValue::Float(repeat_edge_pixels),
                })
                .expect("valid repeat edge weight");
        }
        effect
    }

    #[test]
    fn gaussian_blur_reopens_with_exact_axis_support_and_device_window() {
        use crate::BoxBlurDirection;
        for (radius, dir, repeat) in [
            (1., BoxBlurDirection::Horizontal, 0.),
            (12., BoxBlurDirection::HorizontalAndVertical, 1.),
            (193.75, BoxBlurDirection::Vertical, 0.375),
            (30000., BoxBlurDirection::HorizontalAndVertical, 0.8),
        ] {
            let node = gaussian_blur_for_test(radius, Some(dir.key()), Some(repeat));
            let restored: EffectNode =
                serde_json::from_str(&serde_json::to_string(&node).unwrap()).unwrap();
            let graph =
                crate::compile_clip_effect_graph(&[restored], &[], tt(0), TEST_WORKING_SPACE)
                    .unwrap();
            let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            let [crate::EffectGpuStage::Spatial { pass, node_id }] = pipeline.stages() else {
                panic!("expected a single spatial stage");
            };
            let crate::EffectGpuSpatialPass::GaussianBlur { grade } = pass else {
                panic!("expected a Gaussian window");
            };
            assert_eq!(
                *grade,
                crate::GaussianBlurGrade::new(radius, dir, repeat).unwrap()
            );
            let kernel = crate::adjustment::gaussian_fractional_box_kernel(radius);
            assert_eq!(grade.kernel().whole_radius(), kernel.whole_radius as u32);
            assert_eq!(grade.kernel().fraction(), kernel.edge_weight);
            let reach = crate::adjustment::gaussian_blur_input_halo(radius).unwrap();
            let horizontal_pixels = reach * u32::from(dir.blurs_horizontal());
            let vertical_pixels = reach * u32::from(dir.blurs_vertical());
            assert_eq!(
                (pass.horizontal_halo(), pass.vertical_halo()),
                (horizontal_pixels, vertical_pixels)
            );
            assert_eq!(
                graph.execution_envelope().aggregate().roi_propagation,
                crate::EffectRoiPropagation::Expand { horizontal_pixels, vertical_pixels }
            );
            assert_eq!(
                graph.node_execution_modes(*node_id),
                Some(
                    crate::EffectExecutionModes::CPU_F32
                        .union(crate::EffectExecutionModes::GPU_F32)
                )
            );
        }
    }

    fn gaussian_blur_render_op(graph: &EffectRenderGraph) -> Option<EffectRenderOp> {
        graph.nodes.iter().find_map(|node| {
            let op = match &node.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } => op,
                _ => return None,
            };
            match op {
                op @ EffectRenderOp::GaussianBlur { .. }
                | op @ EffectRenderOp::GaussianBlurControlled { .. } => Some(op.clone()),
                _ => None,
            }
        })
    }

    fn gaussian_blur_tamper(
        parameter: &str,
        replacement: serde_json::Value,
    ) -> EffectGraphBuildError {
        let effect =
            instantiate_effect_node(EffectType::GaussianBlur).expect("registered Gaussian blur");
        let mut document = serde_json::to_value(effect).expect("serialize Gaussian blur");
        overwrite_static_value(
            &mut document,
            &EffectType::GaussianBlur.property_path(parameter),
            replacement,
        );
        let tampered: EffectNode =
            serde_json::from_value(document).expect("reopen tampered Gaussian blur");
        build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("tampered Gaussian blur controls must be rejected")
    }

    #[test]
    fn gaussian_blur_schema_exposes_direction_and_continuous_repeat_edge_pixels() {
        let definition = effect_definition(&EffectType::GaussianBlur).expect("blur definition");
        let properties = definition.default_properties();
        let property = |parameter: &str| {
            let id = builtin_parameter_id(&EffectType::GaussianBlur, parameter);
            properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &id)
                .map(|(_, property)| property)
                .expect("Gaussian blur parameter")
        };
        assert_eq!(properties.iter().count(), 3);

        let radius = property("radius");
        assert_eq!(radius.static_value(), &PropertyValue::Float(12.0));
        assert!(radius.descriptor.schema.is_animatable);
        let radius_numeric = radius
            .descriptor
            .schema
            .numeric
            .as_ref()
            .and_then(|contracts| contracts.first())
            .copied()
            .expect("radius numeric contract");
        assert_eq!(radius_numeric.hard_range.min, 0.0);
        assert_eq!(radius_numeric.hard_range.max, 30_000.0);
        assert_eq!(radius_numeric.soft_range.min, 0.0);
        assert_eq!(radius_numeric.soft_range.max, 30_000.0);
        assert_eq!(radius_numeric.step, Some(0.1));

        let direction = property("direction");
        assert_eq!(
            direction.descriptor.schema.value_type,
            mondrian_core::automation::PropertyValueType::Enum
        );
        assert_eq!(
            direction.static_value(),
            &PropertyValue::Enum("horizontal_and_vertical".to_owned())
        );
        assert!(!direction.descriptor.schema.is_animatable);
        let options = &direction.descriptor.schema.enum_options;
        assert_eq!(
            options.iter().map(|option| option.key.as_str()).collect::<Vec<_>>(),
            ["horizontal_and_vertical", "horizontal", "vertical"]
        );
        assert_eq!(
            options.iter().map(|option| option.message_id.as_str()).collect::<Vec<_>>(),
            [
                "builtin.gaussian_blur.direction.horizontal_and_vertical",
                "builtin.gaussian_blur.direction.horizontal",
                "builtin.gaussian_blur.direction.vertical",
            ]
        );
        assert_eq!(
            options.iter().map(|option| option.display_name.as_str()).collect::<Vec<_>>(),
            ["水平和垂直", "水平", "垂直"]
        );
        assert_eq!(
            direction.descriptor.ui_metadata.group_name.as_deref(),
            Some("模糊")
        );

        let repeat = property("repeat_edge_pixels");
        assert_eq!(
            repeat.descriptor.schema.value_type,
            mondrian_core::automation::PropertyValueType::Float
        );
        assert_eq!(repeat.static_value(), &PropertyValue::Float(1.0));
        assert!(repeat.descriptor.schema.is_animatable);
        let repeat_numeric = repeat
            .descriptor
            .schema
            .numeric
            .as_ref()
            .and_then(|contracts| contracts.first())
            .copied()
            .expect("repeat edge numeric contract");
        assert_eq!(repeat_numeric.hard_range.min, 0.0);
        assert_eq!(repeat_numeric.hard_range.max, 1.0);
        assert_eq!(repeat_numeric.soft_range.min, 0.0);
        assert_eq!(repeat_numeric.soft_range.max, 1.0);
        assert_eq!(repeat_numeric.step, Some(0.01));
        assert_eq!(
            repeat.descriptor.ui_metadata.group_name.as_deref(),
            Some("模糊")
        );
    }

    #[test]
    fn gaussian_blur_builder_preserves_legacy_defaults_and_authors_controlled_values() {
        let default_effect =
            instantiate_effect_node(EffectType::GaussianBlur).expect("Gaussian blur default");
        let default_graph = build_effect_render_graph(&[default_effect], tt(0), TEST_WORKING_SPACE)
            .expect("default graph");
        match gaussian_blur_render_op(&default_graph) {
            Some(EffectRenderOp::GaussianBlur { radius }) => {
                assert_eq!(radius.to_bits(), 12.0_f32.to_bits())
            }
            other => panic!("default Gaussian blur must stay the legacy op: {other:?}"),
        }

        let explicit_defaults =
            gaussian_blur_for_test(12.0, Some("horizontal_and_vertical"), Some(1.0));
        let graph = build_effect_render_graph(&[explicit_defaults], tt(0), TEST_WORKING_SPACE)
            .expect("explicit default graph");
        match gaussian_blur_render_op(&graph) {
            Some(EffectRenderOp::GaussianBlur { radius }) => {
                assert_eq!(radius.to_bits(), 12.0_f32.to_bits())
            }
            other => panic!("explicit defaults must stay the legacy op: {other:?}"),
        }

        for (direction, repeat) in [
            (crate::BoxBlurDirection::Horizontal, 1.0_f32),
            (crate::BoxBlurDirection::Vertical, 0.25),
            (crate::BoxBlurDirection::HorizontalAndVertical, 0.5),
        ] {
            let effect = gaussian_blur_for_test(9.5, Some(direction.key()), Some(repeat));
            let graph = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
                .expect("controlled graph");
            match gaussian_blur_render_op(&graph) {
                Some(EffectRenderOp::GaussianBlurControlled { grade }) => {
                    assert_eq!(grade.radius().to_bits(), 9.5_f32.to_bits());
                    assert_eq!(grade.direction(), direction);
                    assert_eq!(grade.repeat_edge_pixels().to_bits(), repeat.to_bits());
                }
                other => panic!("non-default controls must use the controlled op: {other:?}"),
            }
        }

        for direction in ["horizontal", "vertical", "horizontal_and_vertical"] {
            let zero = gaussian_blur_for_test(0.0, Some(direction), Some(0.0));
            let graph = build_effect_render_graph(&[zero], tt(0), TEST_WORKING_SPACE)
                .expect("identity graph");
            assert!(graph.is_identity(), "radius zero emits an identity graph");
        }
    }

    #[test]
    fn gaussian_blur_builder_rejects_invalid_author_state_with_identifiable_reasons() {
        for radius in [-0.1, 30_001.0] {
            let error = gaussian_blur_tamper("radius", serde_json::json!({"Float": radius}));
            assert!(
                matches!(
                    &error,
                    EffectGraphBuildError::InvalidAuthorState { reason, .. }
                        if reason.contains("gaussian blur radius")
                ),
                "unexpected radius error: {error:?}"
            );
        }

        let unknown_direction =
            gaussian_blur_tamper("direction", serde_json::json!({"Enum": "diagonal"}));
        assert!(matches!(
            &unknown_direction,
            EffectGraphBuildError::InvalidAuthorState { reason, .. }
                if reason.contains("gaussian blur direction")
        ));

        for (parameter, replacement, expected_reason) in [
            (
                "repeat_edge_pixels",
                serde_json::json!({"Float": -0.01}),
                "repeat edge pixels",
            ),
            (
                "repeat_edge_pixels",
                serde_json::json!({"Float": 1.01}),
                "repeat edge pixels",
            ),
            (
                "repeat_edge_pixels",
                serde_json::json!({"Bool": false}),
                "repeat edge pixels",
            ),
            ("direction", serde_json::json!({"Float": 1.0}), "direction"),
        ] {
            let error = gaussian_blur_tamper(parameter, replacement);
            assert!(
                matches!(
                    &error,
                    EffectGraphBuildError::InvalidAuthorState { reason, .. }
                        if reason.contains(expected_reason)
                ),
                "unexpected {parameter} error: {error:?}"
            );
        }

        let zero_radius = gaussian_blur_for_test(0.0, None, None);
        let mut document = serde_json::to_value(&zero_radius).expect("serialize zero radius");
        overwrite_static_value(
            &mut document,
            &EffectType::GaussianBlur.property_path("direction"),
            serde_json::json!({"Enum": "diagonal"}),
        );
        let tampered: EffectNode =
            serde_json::from_value(document).expect("reopen zero-radius Gaussian blur");
        let error = build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("malformed controls are rejected even at an identity radius");
        assert!(
            matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains("gaussian blur direction")
            ),
            "unexpected zero-radius direction error: {error:?}"
        );
    }

    #[test]
    fn gaussian_blur_builder_rejects_a_non_finite_radius_from_a_reopened_node() {
        let mut effect =
            instantiate_effect_node(EffectType::GaussianBlur).expect("Gaussian blur node");
        let path = EffectType::GaussianBlur.property_path("radius");
        let mut descriptor =
            effect.properties.property(&path).expect("radius property").descriptor.clone();
        descriptor.schema.default_value = PropertyValue::Float(f32::NAN);
        effect
            .properties
            .upsert(mondrian_core::automation::AnimatedProperty::from_descriptor(descriptor));
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("non-finite radius must be rejected before any op is emitted");
        assert!(
            matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains("gaussian blur radius")
            ),
            "unexpected non-finite radius error: {error:?}"
        );
    }

    #[test]
    fn gaussian_blur_grade_validates_its_controls_and_detects_the_legacy_default() {
        use crate::{BoxBlurDirection, GaussianBlurError};

        for radius in [-0.1, 30_000.1, f32::NAN, f32::INFINITY] {
            assert_eq!(
                crate::GaussianBlurGrade::new(radius, BoxBlurDirection::Horizontal, 1.0),
                Err(GaussianBlurError::Radius)
            );
        }
        for repeat in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
            assert_eq!(
                crate::GaussianBlurGrade::new(12.0, BoxBlurDirection::Vertical, repeat),
                Err(GaussianBlurError::RepeatEdgePixels)
            );
        }
        for radius in [0.0, 30_000.0] {
            for direction in BoxBlurDirection::ALL {
                for repeat in [0.0, 1.0] {
                    assert!(crate::GaussianBlurGrade::new(radius, direction, repeat).is_ok());
                }
            }
        }
        let legacy =
            crate::GaussianBlurGrade::new(12.0, BoxBlurDirection::HorizontalAndVertical, 1.0)
                .unwrap();
        assert!(legacy.is_legacy_default());
        assert!(
            !crate::GaussianBlurGrade::new(12.0, BoxBlurDirection::Horizontal, 1.0)
                .unwrap()
                .is_legacy_default()
        );
        assert!(
            !crate::GaussianBlurGrade::new(12.0, BoxBlurDirection::HorizontalAndVertical, 0.5)
                .unwrap()
                .is_legacy_default()
        );
    }

    #[test]
    fn gaussian_blur_controlled_has_its_own_hash_and_shape_identity() {
        use crate::{
            heterogeneous_execution::effect_operation_shape_tag, BoxBlurDirection,
            GaussianBlurGrade,
        };
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn signature(op: &EffectRenderOp) -> u64 {
            let mut hasher = DefaultHasher::new();
            op.hash_signature(&mut hasher);
            hasher.finish()
        }

        let grade = GaussianBlurGrade::new(7.5, BoxBlurDirection::Vertical, 0.25).unwrap();
        let op = EffectRenderOp::GaussianBlurControlled { grade };
        let mut expected = DefaultHasher::new();
        183_u8.hash(&mut expected);
        7.5_f32.to_bits().hash(&mut expected);
        BoxBlurDirection::Vertical.key().hash(&mut expected);
        0.25_f32.to_bits().hash(&mut expected);
        assert_eq!(signature(&op), expected.finish());
        assert_eq!(effect_operation_shape_tag(&op), 184);
        assert_eq!(op.estimated_cost(), 4);
        assert_eq!(
            signature(&op),
            signature(&EffectRenderOp::GaussianBlurControlled { grade })
        );

        let mut grades = vec![
            GaussianBlurGrade::new(7.5, BoxBlurDirection::HorizontalAndVertical, 1.0).unwrap(),
            GaussianBlurGrade::new(7.5, BoxBlurDirection::Horizontal, 1.0).unwrap(),
            GaussianBlurGrade::new(7.5, BoxBlurDirection::Vertical, 1.0).unwrap(),
            GaussianBlurGrade::new(7.5, BoxBlurDirection::HorizontalAndVertical, 0.25).unwrap(),
        ];
        grades.push(
            GaussianBlurGrade::new(8.5, BoxBlurDirection::HorizontalAndVertical, 0.25).unwrap(),
        );
        let mut signatures = grades
            .into_iter()
            .map(|grade| signature(&EffectRenderOp::GaussianBlurControlled { grade }))
            .collect::<Vec<_>>();
        signatures.push(signature(&EffectRenderOp::GaussianBlur { radius: 7.5 }));
        signatures.sort_unstable();
        let count = signatures.len();
        signatures.dedup();
        assert_eq!(signatures.len(), count);
    }

    fn crop_for_test(
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        zoom: Option<bool>,
        feather: Option<f32>,
    ) -> EffectNode {
        let mut effect = instantiate_effect_node(EffectType::Crop).expect("registered Crop");
        for (parameter, value) in [
            ("left", PropertyValue::Float(left)),
            ("top", PropertyValue::Float(top)),
            ("right", PropertyValue::Float(right)),
            ("bottom", PropertyValue::Float(bottom)),
        ] {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Crop.property_path(parameter),
                    value,
                })
                .expect("valid Crop inset");
        }
        if let Some(zoom) = zoom {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Crop.property_path("zoom"),
                    value: PropertyValue::Bool(zoom),
                })
                .expect("valid Crop zoom");
        }
        if let Some(feather) = feather {
            effect
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: EffectType::Crop.property_path("feather"),
                    value: PropertyValue::Float(feather),
                })
                .expect("valid Crop feather");
        }
        effect
    }

    fn crop_render_op(graph: &EffectRenderGraph) -> Option<EffectRenderOp> {
        graph.nodes.iter().find_map(|node| {
            let op = match &node.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } => op,
                _ => return None,
            };
            match op {
                op @ EffectRenderOp::Crop { .. } | op @ EffectRenderOp::CropControlled { .. } => {
                    Some(op.clone())
                }
                _ => None,
            }
        })
    }

    fn crop_tamper(parameter: &str, replacement: serde_json::Value) -> EffectGraphBuildError {
        let effect = instantiate_effect_node(EffectType::Crop).expect("registered Crop");
        let mut document = serde_json::to_value(effect).expect("serialize Crop");
        overwrite_static_value(
            &mut document,
            &EffectType::Crop.property_path(parameter),
            replacement,
        );
        let tampered: EffectNode = serde_json::from_value(document).expect("reopen tampered Crop");
        build_effect_render_graph(&[tampered], tt(0), TEST_WORKING_SPACE)
            .expect_err("tampered Crop controls must be rejected")
    }

    #[test]
    fn crop_schema_exposes_six_controls_with_units_bounds_and_defaults() {
        let definition = effect_definition(&EffectType::Crop).expect("Crop definition");
        let properties = definition.default_properties();
        let property = |parameter: &str| {
            let id = builtin_parameter_id(&EffectType::Crop, parameter);
            properties
                .iter()
                .find(|(_, property)| property.descriptor.parameter_id() == &id)
                .map(|(_, property)| property)
                .expect("Crop parameter")
        };
        assert_eq!(properties.iter().count(), 6);

        for (parameter, name) in [
            ("left", "左侧"),
            ("top", "顶部"),
            ("right", "右侧"),
            ("bottom", "底部"),
        ] {
            let inset = property(parameter);
            assert_eq!(inset.static_value(), &PropertyValue::Float(0.0));
            assert_eq!(inset.descriptor.display_name, name);
            assert_eq!(
                inset.descriptor.schema.value_type,
                mondrian_core::automation::PropertyValueType::Float
            );
            assert!(inset.descriptor.schema.is_animatable);
            assert_eq!(inset.descriptor.schema.unit, ParameterUnit::Percent);
            assert_eq!(
                inset.descriptor.ui_metadata.group_name.as_deref(),
                Some("裁切")
            );
            let numeric = inset
                .descriptor
                .schema
                .numeric
                .as_ref()
                .and_then(|contracts| contracts.first())
                .copied()
                .expect("Crop inset numeric contract");
            assert_eq!(numeric.hard_range.min, 0.0);
            assert_eq!(numeric.hard_range.max, 100.0);
            assert_eq!(numeric.soft_range.min, 0.0);
            assert_eq!(numeric.soft_range.max, 100.0);
            assert_eq!(numeric.step, Some(0.1));
        }

        let zoom = property("zoom");
        assert_eq!(zoom.static_value(), &PropertyValue::Bool(false));
        assert_eq!(zoom.descriptor.display_name, "缩放");
        assert_eq!(
            zoom.descriptor.schema.value_type,
            mondrian_core::automation::PropertyValueType::Bool
        );
        assert_eq!(zoom.descriptor.schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            zoom.descriptor.ui_metadata.group_name.as_deref(),
            Some("裁切")
        );
        assert!(zoom.descriptor.schema.is_animatable);
        assert!(zoom.descriptor.schema.numeric.is_none());

        let feather = property("feather");
        assert_eq!(feather.static_value(), &PropertyValue::Float(0.0));
        assert_eq!(feather.descriptor.display_name, "羽化边缘");
        assert_eq!(
            feather.descriptor.schema.value_type,
            mondrian_core::automation::PropertyValueType::Float
        );
        assert!(feather.descriptor.schema.is_animatable);
        assert_eq!(feather.descriptor.schema.unit, ParameterUnit::Pixels);
        assert_eq!(
            feather.descriptor.ui_metadata.group_name.as_deref(),
            Some("裁切")
        );
        let feather_numeric = feather
            .descriptor
            .schema
            .numeric
            .as_ref()
            .and_then(|contracts| contracts.first())
            .copied()
            .expect("Crop feather numeric contract");
        assert_eq!(feather_numeric.hard_range.min, 0.0);
        assert_eq!(feather_numeric.hard_range.max, 100.0);
        assert_eq!(feather_numeric.soft_range.min, 0.0);
        assert_eq!(feather_numeric.soft_range.max, 100.0);
        assert_eq!(feather_numeric.step, Some(0.1));
    }

    #[test]
    fn crop_builder_keeps_legacy_routing_and_emits_controlled_controls() {
        let default_effect = instantiate_effect_node(EffectType::Crop).expect("Crop default");
        let default_graph = build_effect_render_graph(&[default_effect], tt(0), TEST_WORKING_SPACE)
            .expect("default Crop graph");
        assert!(default_graph.is_identity());
        assert!(crop_render_op(&default_graph).is_none());

        for (zoom, feather) in [
            (None, None),
            (Some(false), None),
            (Some(false), Some(0.0)),
            (Some(false), Some(-0.0)),
        ] {
            let graph = build_effect_render_graph(
                &[crop_for_test(10.0, 20.0, 30.0, 40.0, zoom, feather)],
                tt(0),
                TEST_WORKING_SPACE,
            )
            .expect("legacy Crop graph");
            match crop_render_op(&graph) {
                Some(EffectRenderOp::Crop { left, top, right, bottom }) => {
                    assert_eq!(left.to_bits(), (10.0_f32 / 100.0).to_bits());
                    assert_eq!(top.to_bits(), (20.0_f32 / 100.0).to_bits());
                    assert_eq!(right.to_bits(), (30.0_f32 / 100.0).to_bits());
                    assert_eq!(bottom.to_bits(), (40.0_f32 / 100.0).to_bits());
                }
                other => panic!("legacy Crop controls must keep the legacy op: {other:?}"),
            }
        }

        // Insets at or below the legacy 1e-6 threshold with no other control
        // remain an identity, exactly as the old builder rounded them away.
        let tiny_graph = build_effect_render_graph(
            &[crop_for_test(0.00001, 0.0, 0.0, 0.0, None, None)],
            tt(0),
            TEST_WORKING_SPACE,
        )
        .expect("tiny inset Crop graph");
        assert!(tiny_graph.is_identity());
        assert!(crop_render_op(&tiny_graph).is_none());

        for (left, top, right, bottom, zoom, feather) in [
            (0.0_f32, 0.0, 0.0, 0.0, Some(true), None),
            (0.0, 0.0, 0.0, 0.0, Some(false), Some(7.5)),
            (10.0, 20.0, 30.0, 40.0, Some(false), Some(7.5)),
            (10.0, 20.0, 30.0, 40.0, Some(true), Some(7.5)),
        ] {
            let graph = build_effect_render_graph(
                &[crop_for_test(left, top, right, bottom, zoom, feather)],
                tt(0),
                TEST_WORKING_SPACE,
            )
            .expect("controlled Crop graph");
            match crop_render_op(&graph) {
                Some(EffectRenderOp::CropControlled { grade }) => {
                    assert_eq!(grade.left().to_bits(), (left / 100.0).to_bits());
                    assert_eq!(grade.top().to_bits(), (top / 100.0).to_bits());
                    assert_eq!(grade.right().to_bits(), (right / 100.0).to_bits());
                    assert_eq!(grade.bottom().to_bits(), (bottom / 100.0).to_bits());
                    assert_eq!(grade.zoom(), zoom == Some(true));
                    assert_eq!(grade.feather().to_bits(), feather.unwrap_or(0.0).to_bits());
                }
                other => panic!("authored zoom or feather must use the controlled op: {other:?}"),
            }
        }
    }

    #[test]
    fn crop_builder_rejects_invalid_or_tampered_controls_with_identifiable_reasons() {
        for parameter in ["left", "top", "right", "bottom"] {
            for inset in [-0.001_f32, 100.001] {
                let error = crop_tamper(parameter, serde_json::json!({"Float": inset}));
                assert!(
                    matches!(
                        &error,
                        EffectGraphBuildError::InvalidAuthorState { reason, .. }
                            if reason.contains("crop inset")
                    ),
                    "unexpected inset error for {parameter}={inset}: {error:?}"
                );
            }
            let error = crop_tamper(parameter, serde_json::json!({"Bool": false}));
            assert!(
                matches!(
                    &error,
                    EffectGraphBuildError::InvalidAuthorState { reason, .. }
                        if reason.contains(&format!("crop {parameter} inset must be a number"))
                ),
                "unexpected inset type error for {parameter}: {error:?}"
            );
        }

        let error = crop_tamper("zoom", serde_json::json!({"Float": 1.0}));
        assert!(
            matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains("crop zoom must be a boolean")
            ),
            "unexpected zoom error: {error:?}"
        );
        for (parameter, replacement, expected_reason) in [
            (
                "feather",
                serde_json::json!({"Float": -0.01}),
                "crop edge feather",
            ),
            (
                "feather",
                serde_json::json!({"Float": 100.001}),
                "crop edge feather",
            ),
            (
                "feather",
                serde_json::json!({"Bool": false}),
                "crop edge feather must be a number",
            ),
        ] {
            let error = crop_tamper(parameter, replacement);
            assert!(
                matches!(
                    &error,
                    EffectGraphBuildError::InvalidAuthorState { reason, .. }
                        if reason.contains(expected_reason)
                ),
                "unexpected feather error: {error:?}"
            );
        }
    }

    #[test]
    fn crop_builder_rejects_a_non_finite_feather_from_a_reopened_node() {
        let mut effect = crop_for_test(0.0, 0.0, 0.0, 0.0, Some(true), None);
        let path = EffectType::Crop.property_path("feather");
        let mut descriptor =
            effect.properties.property(&path).expect("feather property").descriptor.clone();
        descriptor.schema.default_value = PropertyValue::Float(f32::NAN);
        effect
            .properties
            .upsert(mondrian_core::automation::AnimatedProperty::from_descriptor(descriptor));
        let error = build_effect_render_graph(&[effect], tt(0), TEST_WORKING_SPACE)
            .expect_err("non-finite feather must be rejected before any op is emitted");
        assert!(
            matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains("crop edge feather")
            ),
            "unexpected non-finite feather error: {error:?}"
        );
    }

    #[test]
    fn crop_controlled_has_its_own_hash_shape_requirements_and_cost() {
        use crate::{heterogeneous_execution::effect_operation_shape_tag, CropGrade};
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn signature(op: &EffectRenderOp) -> u64 {
            let mut hasher = DefaultHasher::new();
            op.hash_signature(&mut hasher);
            hasher.finish()
        }

        let grade = CropGrade::new(0.125, 0.25, 0.0625, 0.5, true, 1.5).unwrap();
        let op = EffectRenderOp::CropControlled { grade };
        let mut expected = DefaultHasher::new();
        185_u8.hash(&mut expected);
        0.125_f32.to_bits().hash(&mut expected);
        0.25_f32.to_bits().hash(&mut expected);
        0.0625_f32.to_bits().hash(&mut expected);
        0.5_f32.to_bits().hash(&mut expected);
        true.hash(&mut expected);
        1.5_f32.to_bits().hash(&mut expected);
        assert_eq!(signature(&op), expected.finish());
        assert_eq!(effect_operation_shape_tag(&op), 185);
        assert_eq!(op.estimated_cost(), 2);
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&op),
            1,
            "controlled Crop allocates one output scratch plane"
        );
        assert_eq!(
            signature(&op),
            signature(&EffectRenderOp::CropControlled { grade })
        );

        let zoom_requirements = crate::graph::render_op_requirements(&op);
        assert!(zoom_requirements.execution_modes.contains(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::Float32,
        ));
        assert!(!zoom_requirements.execution_modes.contains(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::NormalizedU8,
        ));
        assert!(zoom_requirements.execution_modes.contains(
            crate::EffectProcessingBackend::Gpu,
            crate::EffectWorkingPrecision::Float32,
        ));
        assert_eq!(
            zoom_requirements.roi_from_effect_input,
            crate::EffectRoiPropagation::FullFrame
        );

        let feather_only = EffectRenderOp::CropControlled {
            grade: CropGrade::new(0.125, 0.25, 0.0625, 0.5, false, 1.5).unwrap(),
        };
        let feather_requirements = crate::graph::render_op_requirements(&feather_only);
        assert!(feather_requirements.execution_modes.contains(
            crate::EffectProcessingBackend::Cpu,
            crate::EffectWorkingPrecision::Float32,
        ));
        assert!(feather_requirements.execution_modes.contains(
            crate::EffectProcessingBackend::Gpu,
            crate::EffectWorkingPrecision::Float32,
        ));
        assert_eq!(
            feather_requirements.roi_from_effect_input,
            crate::EffectRoiPropagation::PixelLocal
        );

        let mut grades = vec![
            grade,
            CropGrade::new(0.25, 0.25, 0.0625, 0.5, true, 1.5).unwrap(),
            CropGrade::new(0.125, 0.125, 0.0625, 0.5, true, 1.5).unwrap(),
            CropGrade::new(0.125, 0.25, 0.125, 0.5, true, 1.5).unwrap(),
            CropGrade::new(0.125, 0.25, 0.0625, 0.25, true, 1.5).unwrap(),
            CropGrade::new(0.125, 0.25, 0.0625, 0.5, false, 1.5).unwrap(),
            CropGrade::new(0.125, 0.25, 0.0625, 0.5, true, 1.25).unwrap(),
        ];
        grades.push(CropGrade::new(0.125, 0.25, 0.0625, 0.5, true, 1.5).unwrap());
        let mut signatures = grades
            .into_iter()
            .map(|grade| signature(&EffectRenderOp::CropControlled { grade }))
            .collect::<Vec<_>>();
        signatures.push(signature(&EffectRenderOp::Crop {
            left: 0.125,
            top: 0.25,
            right: 0.0625,
            bottom: 0.5,
        }));
        signatures.sort_unstable();
        let count = signatures.len();
        signatures.dedup();
        // The list intentionally contains one repeated controlled grade; the
        // legacy hard crop must not collide with any controlled signature.
        assert_eq!(signatures.len(), count - 1);
    }

    #[test]
    fn crop_definition_envelope_admits_authored_legacy_and_controlled_gpu() {
        use crate::EffectExecutionModes;
        use crate::EffectGraphNodeKind;
        use crate::EffectProcessingBackend::{Cpu, Gpu};
        use crate::EffectRoiPropagation;
        use crate::EffectWorkingPrecision::{Float32, NormalizedU8};

        let contract = builtin_effect_execution_contract(&EffectType::Crop);
        assert_eq!(
            contract.execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);

        let compiled_modes = |effect: &EffectNode| {
            let prepared = crate::prepared::PreparedEffectProgram::prepare(
                std::slice::from_ref(effect),
                &[],
                TEST_WORKING_SPACE,
            )
            .expect("authored Crop graph");
            let compiled = prepared.evaluate(tt(0)).expect("compiled authored Crop");
            let node = compiled
                .graph()
                .nodes
                .iter()
                .find(|node| {
                    let op = match &node.kind {
                        EffectGraphNodeKind::UnaryEffect { op, .. }
                        | EffectGraphNodeKind::DomainEffect { op, .. } => op,
                        _ => return false,
                    };
                    matches!(
                        op,
                        EffectRenderOp::Crop { .. } | EffectRenderOp::CropControlled { .. }
                    )
                })
                .expect("compiled Crop render node");
            let op = crop_render_op(compiled.graph()).expect("Crop render op");
            let pipeline =
                crate::lower_effect_graph_to_gpu_pipeline(&compiled).expect("crop pipeline");
            match pipeline.stages() {
                [crate::EffectGpuStage::Spatial {
                    pass: crate::EffectGpuSpatialPass::CropZoom { grade },
                    ..
                }] => {
                    assert!(grade.zoom());
                    assert!(crate::lower_effect_graph_to_gpu_plan(&compiled).is_err());
                }
                [crate::EffectGpuStage::PointOps { operations, .. }] => match &operations[..] {
                    [crate::EffectGpuPointOp::Crop { .. }] => {
                        assert!(matches!(op, EffectRenderOp::Crop { .. }))
                    }
                    [crate::EffectGpuPointOp::CropFeather { grade }] => {
                        assert!(!grade.zoom());
                        assert!(grade.feather() > 0.);
                    }
                    _ => panic!("unexpected crop point operations"),
                },
                _ => panic!("unexpected crop stages"),
            }
            (
                op,
                compiled.node_execution_modes(node.id).expect("Crop node execution modes"),
                compiled.execution_envelope().aggregate().roi_propagation,
            )
        };

        let (legacy_op, legacy_modes, legacy_roi) = compiled_modes(&crop_for_test(
            10.0,
            20.0,
            30.0,
            40.0,
            Some(false),
            Some(0.0),
        ));
        assert!(matches!(legacy_op, EffectRenderOp::Crop { .. }));
        assert!(legacy_modes.contains(Cpu, Float32));
        assert!(legacy_modes.contains(Gpu, Float32));
        assert!(!legacy_modes.contains(Cpu, NormalizedU8));
        assert_eq!(legacy_roi, EffectRoiPropagation::PixelLocal);
        assert_eq!(
            crate::graph::render_op_requirements(&legacy_op).roi_from_effect_input,
            EffectRoiPropagation::PixelLocal
        );

        for (zoom, feather) in [(true, 0.0), (false, 5.0), (true, 5.0)] {
            let (controlled_op, controlled_modes, controlled_roi) = compiled_modes(&crop_for_test(
                10.0,
                20.0,
                30.0,
                40.0,
                Some(zoom),
                Some(feather),
            ));
            assert!(matches!(
                controlled_op,
                EffectRenderOp::CropControlled { .. }
            ));
            assert_eq!(
                controlled_modes,
                EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
            );
            assert!(controlled_modes.contains(Gpu, Float32));
            assert_eq!(
                controlled_roi,
                if zoom {
                    EffectRoiPropagation::FullFrame
                } else {
                    EffectRoiPropagation::PixelLocal
                }
            );
            assert_eq!(
                crate::graph::render_op_requirements(&controlled_op).roi_from_effect_input,
                if zoom {
                    EffectRoiPropagation::FullFrame
                } else {
                    EffectRoiPropagation::PixelLocal
                }
            );
        }
    }
}

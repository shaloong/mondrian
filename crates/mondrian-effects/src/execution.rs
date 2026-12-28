#[cfg(test)]
use crate::adjustment::apply_custom_render_op_f32;
use crate::adjustment::{
    apply_render_op, blend_adjustment_result, blend_rgba_f32_pixel_seeded, blend_rgba_pixel_seeded,
    unit_to_u8, EffectRasterRegion,
};
#[cfg(test)]
use crate::{
    compile_reference_effect_graph,
    graph::{compile_effect_domain_plan, effect_graph_node_use_counts},
    EffectRenderPlan,
};
use crate::{
    coverage::has_positive_coverage,
    graph::{EffectExecutionSchedule, EffectGraphIdentity},
    CompiledEffectGraph, EffectDomainTransition, EffectExecutionAdmissionError,
    EffectExecutionSession, EffectExecutionSessionConfig, EffectGraphNodeId, EffectGraphNodeKind,
    EffectProcessingBackend, EffectRenderGraph, EffectRenderOp, EffectWorkingPrecision,
};
use mondrian_core::{types::BlendMode, ExecutionCancellationToken, Result as MondrianResult};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

/// An RGBA8 custom visual processor, with straight alpha and encoded channels.
pub type CustomEffectRenderProcessor = Arc<
    dyn Fn(&mut Vec<u8>, u32, u32, &serde_json::Value, i64) -> MondrianResult<()> + Send + Sync,
>;

/// A Float32 custom visual processor, with straight alpha in the graph's color domain.
pub type CustomEffectFloatRenderProcessor = Arc<
    dyn Fn(&mut crate::EffectFloatFrame, &serde_json::Value, i64) -> MondrianResult<()>
        + Send
        + Sync,
>;

type EffectInputContentFingerprint = [u8; 32];

/// Complete semantic identity of a renderer-owned color-domain processor.
///
/// Callers must derive this fingerprint from every value that can change the
/// processor's pixels: the exact color-engine/config identity, working domain,
/// dynamic properties, and implementation revision. Two processors sharing a
/// key assert bit-equivalent behavior. A truncated hash, process generation, or
/// display label is not a valid key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectDomainProcessorCacheKey([u8; 32]);

impl EffectDomainProcessorCacheKey {
    /// Construct a key from a complete canonical semantic fingerprint.
    pub const fn from_complete_semantic_fingerprint(fingerprint: [u8; 32]) -> Self {
        Self(fingerprint)
    }

    /// Return the complete canonical semantic fingerprint.
    pub const fn semantic_fingerprint(self) -> [u8; 32] {
        self.0
    }
}

/// Error returned when an encoded RGBA8 executor cannot honor a compiled
/// effect graph's color-domain contract.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectExecutionError {
    /// A requested upstream image could not be delivered. This is distinct
    /// from an absent media value and never publishes a substitute black frame.
    #[error("effect input delivery failed: {reason}")]
    InputUnavailable { reason: String },
    /// A host input program tried to re-enter an already active named occurrence.
    /// This is an input dependency failure, not a fault of the waiting provider.
    #[error("processor input dependency re-enters active {occurrence_id}")]
    ProcessorInputCycle {
        occurrence_id: crate::EffectProcessorOccurrenceId,
    },
    /// Original typed failure from a time-expanded upstream graph. A waiting
    /// custom processor must not be quarantined for this dependency's failure.
    #[error("upstream temporal graph failed: {source}")]
    TemporalInput {
        #[source]
        source: Box<crate::EffectTemporalExecutionError>,
    },
    /// Original current-frame upstream failure. The waiting provider is not
    /// responsible for this graph's resource, contract or processing failure.
    #[error("upstream Float32 graph failed: {error:?}")]
    FloatInput {
        /// Typed upstream error, retained across the waiting invocation.
        error: Box<EffectFloatExecutionError>,
    },
    /// The graph requires renderer-owned stock-OCIO RGB transitions.
    #[error("effect graph requires {transitions} unresolved RGB color-domain transition(s)")]
    ColorDomainConversionRequired {
        /// Number of explicit RGB-domain edges in the compiled plan.
        transitions: usize,
    },
    /// The graph contains non-convertible data or alpha domain edges.
    #[error("effect graph contains {blockers} non-convertible color-domain blocker(s)")]
    ColorDomainBlocked {
        /// Number of fail-closed domain blockers in the compiled plan.
        blockers: usize,
    },
    /// The raw graph and schedule could not produce a complete domain plan.
    #[error("effect graph does not have a complete color-domain plan")]
    InvalidColorDomainPlan,
    /// The authored linear plan could not compile into a schedulable graph.
    #[error("effect render plan could not compile into a schedulable graph")]
    InvalidGraph,
    /// Auxiliary kernels execute on the scene-linear Float32 path.
    #[error("auxiliary effects require the Float32 executor")]
    AuxiliaryRequiresFloat32,
    /// A render operation received a value outside its admitted author contract.
    #[error("effect operation `{op}` has an invalid `{parameter}` parameter")]
    InvalidRenderParameter {
        /// Stable render-operation name.
        op: &'static str,
        /// Stable parameter name.
        parameter: &'static str,
    },
    /// A custom processor required by the compiled graph is not registered.
    #[error("custom effect processor `{key}` is unavailable")]
    CustomProcessorUnavailable { key: String },
    /// The processor declined to approximate the current interactive frame.
    #[error("custom effect processor `{key}` could not approximate this interactive frame")]
    InteractiveFrameUnavailable {
        /// Actual compiled processor definition.
        key: String,
    },
    /// This healthy provider has no complete-allocation query capability.
    /// Refusal precedes native work and does not enter runtime quarantine.
    #[error("custom effect processor `{key}` has no image-layout query action")]
    ProcessorImageLayoutUnavailable {
        /// Actual compiled processor definition.
        key: String,
    },
    /// This provider keeps its fixed-viewport contract and has no complete output action.
    #[error("custom effect processor `{key}` has no complete-image output action")]
    ProcessorImageOutputUnavailable {
        /// Actual compiled processor definition.
        key: String,
    },
    /// Native metadata/parameters advanced, but actual host output storage failed
    /// before DSP. Actual feedback and residency belong to the original bank.
    #[error("custom effect processor `{key}` preflight storage: {receipt}")]
    ProcessorPreflightResourceRefused {
        /// Actual compiled processor definition.
        key: String,
        /// Canonical bank retention decision and actual storage refusal.
        receipt: Box<crate::EffectProcessorHostResourceRefusalReceipt>,
    },
    /// The actual image sampling does not meet the frozen provider capability.
    /// No processor work or runtime quarantine is performed for this refusal.
    #[error("effect image scale {actual_sampling:?} does not meet {requirement:?}")]
    ImageScaleNotAdmitted {
        /// Immutable requirement of the work that would execute.
        requirement: crate::EffectImageScaleRequirement,
        /// Sampling carried by the actual input or explicit output staging.
        actual_sampling: mondrian_core::ImageSampling,
    },
    /// A custom processor returned an error or panicked without committing its staged pixels.
    #[error("custom effect processor `{key}` failed: {reason}")]
    CustomProcessorFailed { key: String, reason: String },
    /// The invocation could not acquire its working grant; the plugin remains available.
    #[error(
        "custom effect processor `{key}` requires {required_bytes} bytes; grant is {budget_bytes}"
    )]
    CustomProcessorBudgetExceeded {
        /// Exact compiled processor definition.
        key: String,
        /// Bytes required at the rejected working admission stage.
        required_bytes: usize,
        /// Applicable caller-owned byte grant for that admission stage.
        budget_bytes: usize,
    },
    /// An admitted processor could not acquire a host resource before execution.
    /// Its definition is available, and this exact invocation is not replayed.
    #[error("custom effect processor `{key}`: {receipt}")]
    ProcessorHostResourceRefused {
        /// Exact compiler-bound processor definition.
        key: String,
        /// Actual resource refusal and canonical residency decision.
        /// Keep the complete diagnostic off every successful execution's stack.
        receipt: Box<crate::EffectProcessorHostResourceRefusalReceipt>,
    },
    /// The owning scheduler stopped a custom invocation without quarantining it.
    #[error("custom effect processor invocation stopped: {reason:?}")]
    CustomProcessorStopped {
        /// Authoritative scheduler cancellation/deadline reason.
        reason: crate::EffectProcessorStopReason,
    },
    /// Feedback policy refused another occurrence before its DSP callback.
    #[error("processor feedback occurrence capacity {limit} is exhausted")]
    ProcessorFeedbackCapacityExceeded {
        /// Declared maximum occurrences in this actual work.
        limit: usize,
    },
    /// A legal processor requires authored repair; no pixels were published.
    #[error("custom effect processor `{key}` is blocked: {receipt}")]
    ProcessorUserBlocked {
        /// Compiler-bound provider key, never supplied by a native message.
        key: String,
        /// Actual occurrence, owner, feedback and bank retention decision.
        receipt: std::sync::Arc<crate::EffectProcessorFeedbackReceipt>,
    },
    /// A finite temporal operation entered an executor that owns only one
    /// current frame.
    #[error("effect operation requires an exact temporal frame provider")]
    TemporalFrameProviderRequired,
    /// Prepared Mask geometry or raster execution failed.
    #[error("effect Mask node {node_id:?} failed: {source}")]
    MaskRasterFailed {
        /// Mask source node.
        node_id: EffectGraphNodeId,
        /// Typed raster failure.
        #[source]
        source: crate::MaskRasterError,
    },
    /// A complete Float value cannot enter the declared consumer materialization.
    #[error(transparent)]
    FrameContract(#[from] crate::EffectFloatFrameError),
    /// The definition-bound program cannot enter this single-frame executor.
    #[error(transparent)]
    ExecutionContract(#[from] EffectExecutionAdmissionError),
    /// The graph samples an auxiliary slot that the caller did not bind.
    #[error("auxiliary input slot {slot} has no host raster bound")]
    AuxiliaryFrameMissing {
        /// Required auxiliary slot.
        slot: u32,
    },
    /// A bound auxiliary raster cannot be sampled.
    #[error("auxiliary input slot {slot} is invalid: {reason}")]
    InvalidAuxiliaryFrame {
        /// Required auxiliary slot.
        slot: u32,
        /// Stable machine-readable reason.
        reason: &'static str,
    },
    /// Actual auxiliary or expanded raster extents exceed the invocation grant.
    #[error(
        "effect raster graph requires {required_bytes} working bytes; grant is {budget_bytes}"
    )]
    AuxiliaryWorkingSetBudgetExceeded {
        /// Cold raster and scratch peak, excluding borrowed host inputs.
        required_bytes: usize,
        /// Caller-owned scalar working grant.
        budget_bytes: usize,
    },
}

impl EffectExecutionError {
    /// An original processor-class claim that can be retried after release.
    pub fn exclusive_instance_wait(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self {
            Self::ProcessorHostResourceRefused { receipt, .. } => match receipt.refusal {
                crate::EffectProcessorHostResourceRefusal::ExclusiveInstanceInUse {
                    class_origin,
                } => Some(class_origin),
                _ => None,
            },
            Self::TemporalInput { source } => match source.as_ref() {
                crate::EffectTemporalExecutionError::CustomProcessor(error) => {
                    error.exclusive_instance_wait()
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// A recoverable actual processor receipt, without pixel completion evidence.
    pub fn processor_blocked(
        &self,
    ) -> Option<&std::sync::Arc<crate::EffectProcessorFeedbackReceipt>> {
        match self {
            Self::ProcessorUserBlocked { receipt, .. } => Some(receipt),
            _ => None,
        }
    }
}

/// Admit only render scale; PAR and window geometry retain their own authorities.
pub(crate) fn admit_image_scale(
    requirement: crate::EffectImageScaleRequirement,
    actual_sampling: mondrian_core::ImageSampling,
) -> Result<(), EffectExecutionError> {
    if requirement == crate::EffectImageScaleRequirement::Unit && !actual_sampling.is_unit_scale() {
        return Err(EffectExecutionError::ImageScaleNotAdmitted { requirement, actual_sampling });
    }
    Ok(())
}

pub(crate) fn admit_render_op_image_scale(
    op: &EffectRenderOp,
    actual_sampling: mondrian_core::ImageSampling,
) -> Result<(), EffectExecutionError> {
    if let EffectRenderOp::Custom { processor: Some(binding), .. } = op {
        admit_image_scale(binding.image_scale_requirement(), actual_sampling)?;
    }
    Ok(())
}

/// Error returned when an effect graph cannot execute on the float/linear CPU path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectFloatExecutionError {
    /// A complete image value violates its exact association/materialization contract.
    FrameContract(crate::EffectFloatFrameError),
    /// Complete-image placement/support cannot be represented without loss.
    ImageSupport(crate::EffectImageSupportError),
    /// Complete simultaneous backing cannot fit the caller's existing grant.
    WorkingSetBudgetExceeded {
        /// Required bytes in this borrowed input scope.
        required_bytes: usize,
        /// Remaining scope grant after its still-live parent backing.
        budget_bytes: usize,
    },
    /// The owning scheduler canceled the frame or expired its deadline.
    Stopped {
        /// Exact observed scheduler reason, never a plugin runtime fault.
        reason: crate::EffectProcessorStopReason,
    },
    /// The definition-bound program cannot enter this single-frame executor.
    ExecutionContract(EffectExecutionAdmissionError),
    /// A bound custom Float32 processor failed without publishing staged pixels.
    CustomProcessor(EffectExecutionError),
    /// A required auxiliary raster is absent or violates its declaration.
    AuxiliaryInput(EffectExecutionError),
    /// The consumer's Glass scene or sampled layer geometry was unavailable.
    GlassFailed {
        node_id: EffectGraphNodeId,
        source: crate::GlassError,
    },
    /// Mask Path Stroke layout preparation or application failed.
    MaskPathStroke(crate::mask_path_stroke::MaskPathStrokeError),
    /// Particle layout preparation or application failed.
    ParticleSystem(crate::particle_system::ParticleError),
    /// A frozen named OCIO processor failed.
    OcioColorSpaceTransform(crate::OcioColorSpaceTransformError),
    /// Auto Correct admission or Float32 frame execution failed.
    AutoCorrect(crate::AutoCorrectError),
    /// Shadow/Highlight admission or Float32 frame execution failed.
    ShadowHighlight(crate::ShadowHighlightError),
    /// Paint Bucket admission or Float32 frame execution failed.
    PaintBucket(crate::PaintBucketError),
    /// Pixel Polly admission or Float32 frame execution failed.
    PixelPolly(crate::PixelPollyError),
    /// Ball Action admission or Float32 frame execution failed.
    BallAction(crate::BallActionError),
    /// Plasma admission or Float32 frame execution failed.
    Plasma(crate::PlasmaError),
    /// Vegas admission or Float32 frame execution failed.
    Vegas(crate::VegasError),
    /// The full-frame Paint pass could not prepare its brush layout.
    Paint(crate::paint::PaintRasterError),
    /// The full-frame Liquify pass could not prepare its brush layout.
    Liquify(crate::liquify::LiquifyError),
    /// Sensor defect detection or patch preparation failed.
    DeadPixelFixer(crate::dead_pixel_fixer::DeadPixelFixerError),
    /// A Video Collage source or cell geometry violates the compiled plan.
    VideoCollage(crate::VideoCollageError),
    /// The graph contains a node shape or render op that cannot execute in float.
    UnsupportedNode {
        /// Unsupported node id.
        node_id: EffectGraphNodeId,
        /// Specific unsupported reason.
        reason: EffectFloatUnsupportedReason,
    },
    /// The compiled graph did not produce its declared output node.
    MissingOutput {
        /// Missing output node id.
        node_id: EffectGraphNodeId,
    },
    /// Prepared Mask geometry or raster execution failed.
    MaskRasterFailed {
        /// Mask source node.
        node_id: EffectGraphNodeId,
        /// Typed raster failure.
        source: crate::MaskRasterError,
    },
}

impl From<crate::EffectFloatFrameError> for EffectFloatExecutionError {
    fn from(error: crate::EffectFloatFrameError) -> Self {
        Self::FrameContract(error)
    }
}

impl From<crate::EffectImageSupportError> for EffectFloatExecutionError {
    fn from(error: crate::EffectImageSupportError) -> Self {
        Self::ImageSupport(error)
    }
}

impl From<crate::VideoCollageError> for EffectFloatExecutionError {
    fn from(error: crate::VideoCollageError) -> Self {
        Self::VideoCollage(error)
    }
}

impl From<crate::paint::PaintRasterError> for EffectFloatExecutionError {
    fn from(error: crate::paint::PaintRasterError) -> Self {
        Self::Paint(error)
    }
}

impl From<crate::liquify::LiquifyError> for EffectFloatExecutionError {
    fn from(error: crate::liquify::LiquifyError) -> Self {
        Self::Liquify(error)
    }
}

impl From<crate::dead_pixel_fixer::DeadPixelFixerError> for EffectFloatExecutionError {
    fn from(error: crate::dead_pixel_fixer::DeadPixelFixerError) -> Self {
        Self::DeadPixelFixer(error)
    }
}

#[path = "execution_layout.rs"]
mod image_layout;
#[path = "execution_image.rs"]
mod image_values;
use crate::processor_residency::FloatProcessorImageResult;
use image_values::{ScalarImageBuffers, ScalarImageInput, ScalarImageMode, ScalarImageValue};

#[cfg(test)]
#[path = "execution_image_tests.rs"]
mod image_tests;

impl std::fmt::Display for EffectFloatExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExecutionContract(error)
            | Self::CustomProcessor(EffectExecutionError::ExecutionContract(error))
                if matches!(
                    error,
                    EffectExecutionAdmissionError::ContinuitySessionRequired
                        | EffectExecutionAdmissionError::InteractivePreviewUnsupported { .. }
                        | EffectExecutionAdmissionError::SequentialRender(_)
                ) =>
            {
                std::fmt::Display::fmt(error, f)
            }
            Self::CustomProcessor(
                error @ EffectExecutionError::InteractiveFrameUnavailable { .. },
            ) => std::fmt::Display::fmt(error, f),
            _ => write!(f, "{self:?}"),
        }
    }
}

/// Reason an effect graph cannot use the float/linear CPU path yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectFloatUnsupportedReason {
    /// The graph requires renderer-owned OCIO transitions before float ops run.
    ColorDomainConversionRequired {
        /// Number of explicit RGB-domain edges in the compiled plan.
        transitions: usize,
    },
    /// The graph contains non-convertible data/alpha domain edges.
    ColorDomainBlocked {
        /// Number of fail-closed domain blockers in the compiled plan.
        blockers: usize,
    },
    /// A renderer-provided color-domain processor failed.
    ColorDomainTransitionFailed {
        /// Source domain of the failed transition.
        from: crate::EffectColorDomain,
        /// Destination domain of the failed transition.
        to: crate::EffectColorDomain,
        /// Processor failure reason.
        reason: String,
    },
    /// The graph node shape cannot execute on the float path.
    UnsupportedGraphNode {
        /// Stable node kind label for diagnostics.
        kind: &'static str,
    },
    /// The render op needs a float implementation before it can run here.
    UnsupportedRenderOp {
        /// Stable render-op label for diagnostics.
        op: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EffectOutputCacheKey {
    graph_identity: EffectGraphIdentity,
    input_fingerprint: EffectInputContentFingerprint,
    width: u32,
    height: u32,
    frame_seed: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EffectFloatOutputCacheKey {
    graph_identity: EffectGraphIdentity,
    input_fingerprint: EffectInputContentFingerprint,
    width: u32,
    height: u32,
    frame_seed: Option<i64>,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
    input_format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EffectNodeOutputCacheKey {
    graph_identity: EffectGraphIdentity,
    node_id: EffectGraphNodeId,
    input_fingerprint: EffectInputContentFingerprint,
    width: u32,
    height: u32,
    frame_seed: Option<i64>,
}

/// Execute a scene-linear render plan on an encoded RGBA8 boundary.
///
/// This is a crate-local legacy/reference helper. Cross-crate production
/// callers compile once and execute the resulting [`CompiledEffectGraph`].
#[cfg(test)]
pub(crate) fn apply_effect_render_plan(
    input: &[u8],
    width: u32,
    height: u32,
    plan: &EffectRenderPlan,
    frame_seed: i64,
) -> std::result::Result<Vec<u8>, EffectExecutionError> {
    if plan.is_identity() || input.is_empty() || width == 0 || height == 0 {
        return Ok(input.to_vec());
    }

    let compiled =
        compile_reference_effect_graph(plan).ok_or(EffectExecutionError::InvalidGraph)?;
    apply_compiled_effect_graph(input, width, height, compiled.as_ref(), frame_seed)
}

/// Execute a raw effect graph when its compiled domain plan needs no conversion.
///
/// Raw graph/schedule execution is intentionally crate-local so callers cannot
/// detach compiler evidence from the sole production [`CompiledEffectGraph`]
/// IR.
#[cfg(test)]
pub(crate) fn apply_effect_render_graph(
    input: &[u8],
    width: u32,
    height: u32,
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
    frame_seed: i64,
) -> std::result::Result<Vec<u8>, EffectExecutionError> {
    let domain_plan = compile_effect_domain_plan(graph, schedule)
        .ok_or(EffectExecutionError::InvalidColorDomainPlan)?;
    validate_encoded_effect_domain_plan(&domain_plan)?;
    if graph.is_identity() || input.is_empty() || width == 0 || height == 0 {
        return Ok(input.to_vec());
    }

    let node_use_counts = effect_graph_node_use_counts(graph);
    execute_effect_graph(
        input,
        width,
        height,
        graph,
        schedule,
        &node_use_counts,
        None, // compiled: Option<&CompiledEffectGraph>
        frame_seed,
        None,
    )
}

fn execute_effect_graph(
    input: &[u8],
    width: u32,
    height: u32,
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
    node_use_counts: &HashMap<EffectGraphNodeId, usize>,
    compiled: Option<&CompiledEffectGraph>,
    frame_seed: i64,
    session: Option<&mut EffectExecutionSession>,
) -> std::result::Result<Vec<u8>, EffectExecutionError> {
    execute_effect_graph_with_auxiliary(
        input,
        width,
        height,
        graph,
        schedule,
        node_use_counts,
        compiled,
        frame_seed,
        session,
        None,
    )
}

/// Execute a graph that may read a host-supplied auxiliary raster.
///
/// `auxiliary` is the encoded RGBA8 raster for graph slot 0. Passing `None` is
/// only valid when the graph declares no auxiliary input; a graph that declares
/// one fails closed with [`EffectExecutionError::AuxiliaryFrameMissing`].
#[allow(clippy::too_many_arguments)]
fn execute_effect_graph_with_auxiliary(
    input: &[u8],
    width: u32,
    height: u32,
    graph: &EffectRenderGraph,
    schedule: &EffectExecutionSchedule,
    node_use_counts: &HashMap<EffectGraphNodeId, usize>,
    compiled: Option<&CompiledEffectGraph>,
    frame_seed: i64,
    mut session: Option<&mut EffectExecutionSession>,
    auxiliary: Option<&crate::AuxiliaryFrame<'_>>,
) -> std::result::Result<Vec<u8>, EffectExecutionError> {
    let required_len = width as usize * height as usize * 4;
    let source_input_fingerprint = compiled.map(|_| {
        let primary = frame_buffer_fingerprint(input);
        match auxiliary {
            Some(frame) => combine_input_fingerprints(primary, auxiliary_frame_fingerprint(frame)),
            None => primary,
        }
    });
    let mut outputs = HashMap::<EffectGraphNodeId, Vec<u8>>::with_capacity(graph.nodes.len());
    let mut remaining_uses = node_use_counts.clone();
    let mut buffer_pool = Vec::<Vec<u8>>::new();
    for node_id in &schedule.ordered_nodes {
        let Some(node) = graph.node(*node_id) else {
            return Err(EffectExecutionError::InvalidGraph);
        };
        match &node.kind {
            EffectGraphNodeKind::Source => {
                let mut frame = take_execution_buffer(&mut buffer_pool, required_len);
                frame.copy_from_slice(input);
                outputs.insert(node.id, frame);
            }
            EffectGraphNodeKind::CustomSource { .. } => {
                return Err(EffectExecutionError::CustomProcessorUnavailable {
                    key: "float_source".to_owned(),
                });
            }
            EffectGraphNodeKind::ExternalInput { slot, .. } => {
                let Some(frame) = (*slot == 0).then_some(auxiliary).flatten() else {
                    return Err(EffectExecutionError::AuxiliaryFrameMissing { slot: *slot });
                };
                validate_auxiliary_frame(frame, *slot, width, height)?;
                outputs.insert(node.id, frame.pixels.to_vec());
            }
            EffectGraphNodeKind::VideoCollage { .. } => {
                return Err(EffectExecutionError::InvalidGraph);
            }
            EffectGraphNodeKind::AuxiliaryEffect {
                input: input_id,
                auxiliary: auxiliary_id,
                op,
                sampling,
                ..
            } => {
                let Some(auxiliary_node) = graph.node(*auxiliary_id) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let EffectGraphNodeKind::ExternalInput { slot, .. } = &auxiliary_node.kind else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(frame) = (*slot == 0).then_some(auxiliary).flatten() else {
                    return Err(EffectExecutionError::AuxiliaryFrameMissing { slot: *slot });
                };
                validate_auxiliary_frame(frame, *slot, width, height)?;
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(cached) = session.as_deref_mut().and_then(|session| {
                        get_cached_node_output(
                            session,
                            compiled,
                            *node_id,
                            width,
                            height,
                            input_fingerprint,
                            frame_seed,
                        )
                    })
                {
                    release_consumed_node_inputs(
                        node,
                        &mut outputs,
                        &mut remaining_uses,
                        &mut buffer_pool,
                        required_len,
                    );
                    outputs.insert(node.id, cached);
                    continue;
                }
                let Some(mut primary) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *input_id,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(auxiliary_buffer) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *auxiliary_id,
                    frame.pixels.len(),
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let applied = {
                    let auxiliary_view = crate::AuxiliaryFrame {
                        pixels: &auxiliary_buffer,
                        extent: frame.extent,
                        transform: frame.transform,
                        policy: frame.policy,
                    };
                    crate::auxiliary::apply_auxiliary_effect(
                        &mut primary,
                        width,
                        height,
                        op,
                        &auxiliary_view,
                        *sampling,
                        frame_seed,
                    )
                };
                release_execution_buffer(&mut buffer_pool, auxiliary_buffer);
                applied?;
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(session) = session.as_deref_mut()
                {
                    put_cached_node_output(
                        session,
                        compiled,
                        *node_id,
                        width,
                        height,
                        input_fingerprint,
                        frame_seed,
                        &primary,
                    );
                }
                outputs.insert(node.id, primary);
            }
            EffectGraphNodeKind::UnaryEffect { input: input_id, op }
            | EffectGraphNodeKind::DomainEffect { input: input_id, op, .. } => {
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(cached) = session.as_deref_mut().and_then(|session| {
                        get_cached_node_output(
                            session,
                            compiled,
                            *node_id,
                            width,
                            height,
                            input_fingerprint,
                            frame_seed,
                        )
                    })
                {
                    release_consumed_node_inputs(
                        node,
                        &mut outputs,
                        &mut remaining_uses,
                        &mut buffer_pool,
                        required_len,
                    );
                    outputs.insert(node.id, cached);
                    continue;
                }
                let Some(mut source) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *input_id,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };

                apply_render_op(&mut source, width, height, op, frame_seed)?;
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(session) = session.as_deref_mut()
                {
                    put_cached_node_output(
                        session,
                        compiled,
                        *node_id,
                        width,
                        height,
                        input_fingerprint,
                        frame_seed,
                        &source,
                    );
                }
                outputs.insert(node.id, source);
            }
            EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(cached) = session.as_deref_mut().and_then(|session| {
                        get_cached_node_output(
                            session,
                            compiled,
                            *node_id,
                            width,
                            height,
                            input_fingerprint,
                            frame_seed,
                        )
                    })
                {
                    release_consumed_node_inputs(
                        node,
                        &mut outputs,
                        &mut remaining_uses,
                        &mut buffer_pool,
                        required_len,
                    );
                    outputs.insert(node.id, cached);
                    continue;
                }
                let Some(mut base_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *base,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(overlay_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *overlay,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                blend_graph_inputs_in_place(
                    &mut base_frame,
                    &overlay_frame,
                    *opacity,
                    *blend_mode,
                    frame_seed,
                );
                release_execution_buffer(&mut buffer_pool, overlay_frame);
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(session) = session.as_deref_mut()
                {
                    put_cached_node_output(
                        session,
                        compiled,
                        *node_id,
                        width,
                        height,
                        input_fingerprint,
                        frame_seed,
                        &base_frame,
                    );
                }
                outputs.insert(node.id, base_frame);
            }
            EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert } => {
                let cancellation = ExecutionCancellationToken::new();
                let raster = crate::PreparedMaskRaster::prepare(
                    shape,
                    crate::EffectFrameExtent::new(width, height),
                    *feather,
                    *expansion,
                    *opacity,
                    &cancellation,
                )
                .map_err(|error| EffectExecutionError::MaskRasterFailed {
                    node_id: node.id,
                    source: error,
                })?;
                let mut rgba = raster
                    .rasterize_rgba_u8(
                        crate::EffectPixelRoi::new(0, 0, width, height),
                        &cancellation,
                    )
                    .map_err(|error| EffectExecutionError::MaskRasterFailed {
                        node_id: node.id,
                        source: error,
                    })?;
                if *invert {
                    invert_alpha_mask_u8_in_place(&mut rgba);
                }
                outputs.insert(node.id, rgba);
            }
            EffectGraphNodeKind::Mask { input: input_id, mask, invert, mask_op } => {
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(cached) = session.as_deref_mut().and_then(|session| {
                        get_cached_node_output(
                            session,
                            compiled,
                            *node_id,
                            width,
                            height,
                            input_fingerprint,
                            frame_seed,
                        )
                    })
                {
                    release_consumed_node_inputs(
                        node,
                        &mut outputs,
                        &mut remaining_uses,
                        &mut buffer_pool,
                        required_len,
                    );
                    outputs.insert(node.id, cached);
                    continue;
                }
                let Some(mut source) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *input_id,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(mask_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *mask,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                apply_alpha_mask_in_place(&mut source, &mask_frame, *invert, *mask_op);
                release_execution_buffer(&mut buffer_pool, mask_frame);
                if let (Some(compiled), Some(input_fingerprint)) =
                    (compiled, source_input_fingerprint)
                    && let Some(session) = session.as_deref_mut()
                {
                    put_cached_node_output(
                        session,
                        compiled,
                        *node_id,
                        width,
                        height,
                        input_fingerprint,
                        frame_seed,
                        &source,
                    );
                }
                outputs.insert(node.id, source);
            }
            EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
                let Some(mut left_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *left,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(right_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *right,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                combine_alpha_masks_u8_in_place(&mut left_frame, &right_frame, *mask_op);
                release_execution_buffer(&mut buffer_pool, right_frame);
                outputs.insert(node.id, left_frame);
            }
            EffectGraphNodeKind::PreviewWindow { .. }
            | EffectGraphNodeKind::GrainSampleBoxes { .. } => {
                return Err(EffectExecutionError::InvalidGraph)
            }
            EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
                let Some(mut base_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *base,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(graded_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *graded,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let Some(matte_frame) = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    *matte,
                    required_len,
                ) else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                matte_mix_u8_in_place(&mut base_frame, &graded_frame, &matte_frame, *amount);
                release_execution_buffer(&mut buffer_pool, graded_frame);
                release_execution_buffer(&mut buffer_pool, matte_frame);
                outputs.insert(node.id, base_frame);
            }
            EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
                let Some(first_id) = inputs.first().copied() else {
                    return Err(EffectExecutionError::InvalidGraph);
                };
                let first = take_graph_input(
                    &mut outputs,
                    &mut remaining_uses,
                    &mut buffer_pool,
                    first_id,
                    required_len,
                )
                .ok_or(EffectExecutionError::InvalidGraph)?;
                let mut result = first;
                for overlay_id in &inputs[1..] {
                    let overlay = take_graph_input(
                        &mut outputs,
                        &mut remaining_uses,
                        &mut buffer_pool,
                        *overlay_id,
                        required_len,
                    )
                    .ok_or(EffectExecutionError::InvalidGraph)?;
                    blend_graph_inputs_in_place(
                        &mut result,
                        &overlay,
                        *opacity,
                        *blend_mode,
                        frame_seed,
                    );
                    release_execution_buffer(&mut buffer_pool, overlay);
                }
                outputs.insert(node.id, result);
            }
        }
    }

    graph
        .output
        .and_then(|output| outputs.remove(&output))
        .ok_or(EffectExecutionError::InvalidGraph)
}

/// Execute a compiled effect graph on encoded RGBA8, failing on unresolved domains.
pub fn apply_compiled_effect_graph(
    input: &[u8],
    width: u32,
    height: u32,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
) -> std::result::Result<Vec<u8>, EffectExecutionError> {
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_rgba8(input, width, height, compiled, frame_seed)
}

impl EffectExecutionSession {
    /// Execute one current-frame compiled graph over encoded RGBA8.
    pub fn apply_compiled_rgba8(
        &mut self,
        input: &[u8],
        width: u32,
        height: u32,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
    ) -> std::result::Result<Vec<u8>, EffectExecutionError> {
        self.apply_compiled_rgba8_with_auxiliary(input, width, height, compiled, None, frame_seed)
    }

    /// Execute a compiled graph that may sample a host auxiliary raster.
    ///
    /// The bound raster participates in both the effect-output and node-output
    /// cache identities, so a different auxiliary raster can never reuse a
    /// cached result computed for another one.
    pub fn apply_compiled_rgba8_with_auxiliary(
        &mut self,
        input: &[u8],
        width: u32,
        height: u32,
        compiled: &CompiledEffectGraph,
        auxiliary: Option<&crate::AuxiliaryFrame<'_>>,
        frame_seed: i64,
    ) -> std::result::Result<Vec<u8>, EffectExecutionError> {
        admit_single_frame_execution(
            compiled,
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::NormalizedU8,
        )?;
        validate_encoded_effect_domain_plan(compiled.domain_plan())?;
        let input_fingerprint = combined_input_fingerprint(input, auxiliary);
        if let Some(cached) = get_cached_effect_output(
            self,
            &input_fingerprint,
            width,
            height,
            compiled,
            frame_seed,
        ) {
            return Ok(cached);
        }

        let output = if auxiliary.is_none() {
            execute_effect_graph(
                input,
                width,
                height,
                compiled.graph(),
                compiled.schedule(),
                compiled.node_use_counts(),
                Some(compiled),
                frame_seed,
                Some(self),
            )?
        } else {
            execute_effect_graph_with_auxiliary(
                input,
                width,
                height,
                compiled.graph(),
                compiled.schedule(),
                compiled.node_use_counts(),
                Some(compiled),
                frame_seed,
                Some(self),
                auxiliary,
            )?
        };

        put_cached_effect_output(
            self,
            &input_fingerprint,
            width,
            height,
            compiled,
            frame_seed,
            &output,
        );
        Ok(output)
    }
}

fn combined_input_fingerprint(
    input: &[u8],
    auxiliary: Option<&crate::AuxiliaryFrame<'_>>,
) -> EffectInputContentFingerprint {
    let primary = frame_buffer_fingerprint(input);
    match auxiliary {
        Some(frame) => combine_input_fingerprints(primary, auxiliary_frame_fingerprint(frame)),
        None => primary,
    }
}

fn validate_encoded_effect_domain_plan(
    plan: &crate::CompiledEffectDomainPlan,
) -> std::result::Result<(), EffectExecutionError> {
    if !plan.blockers.is_empty() {
        return Err(EffectExecutionError::ColorDomainBlocked { blockers: plan.blockers.len() });
    }
    if !plan.transitions.is_empty() {
        return Err(EffectExecutionError::ColorDomainConversionRequired {
            transitions: plan.transitions.len(),
        });
    }
    Ok(())
}

/// Return whether a compiled graph can execute entirely on the float/linear CPU path.
pub fn compiled_effect_graph_supports_rgba_f32(compiled: &CompiledEffectGraph) -> bool {
    validate_float_effect_graph(compiled, false).is_ok()
}

/// Return whether a renderer-provided domain processor makes this graph float-capable.
pub fn compiled_effect_graph_supports_rgba_f32_with_domain_processor(
    compiled: &CompiledEffectGraph,
) -> bool {
    validate_float_effect_graph(compiled, true).is_ok()
}

/// Return whether this graph's topology and operations have an `RGBA f32`
/// implementation.
///
/// This query deliberately ignores execution-contract admission and color
/// domains. A caller selecting a concrete execution route must independently
/// admit the exact backend/precision and prove that the domain plan is
/// resolvable. Keeping those questions separate prevents a stateful, temporal,
/// or GPU-only graph from being misreported as a pixel-shape or color-domain
/// limitation.
pub fn compiled_effect_graph_has_rgba_f32_execution_shape(compiled: &CompiledEffectGraph) -> bool {
    validate_float_effect_graph_shape(compiled).is_ok()
}

/// Return whether this graph's color-domain plan is resolvable on an `RGBA
/// f32` route.
///
/// This query deliberately ignores graph-operation support and execution
/// contracts. `domain_processor_available` means the owning renderer can
/// execute every declared domain transition; explicit domain blockers always
/// fail closed.
pub fn compiled_effect_graph_has_resolvable_rgba_f32_domain(
    compiled: &CompiledEffectGraph,
    domain_processor_available: bool,
) -> bool {
    validate_float_effect_domain(compiled, domain_processor_available).is_ok()
}

/// Execute a compiled graph over linear `f32` RGBA pixels.
///
/// Built-in unary, blend, mask, mask-source, and multi-input nodes execute in
/// the linear float working domain. Custom processors require an explicit float
/// ABI; unsupported processors return structured errors so callers can make a
/// diagnosed fallback decision.
pub fn apply_compiled_effect_graph_rgba_f32(
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_rgba_f32(
        input,
        compiled,
        frame_seed,
        &mut crate::EffectProcessorControl::uncancelled(),
    )
}

/// Execute a compiled float graph with renderer-owned color-domain processors.
///
/// `domain_cache_key` must be the complete stable semantic fingerprint of the
/// exact color engine/config, working space, dynamic properties, and
/// implementation revision used by `processor`. Reusing a key asserts
/// bit-equivalent processing; a truncated hash or process generation is
/// invalid.
pub fn apply_compiled_effect_graph_rgba_f32_with_domain_processor<F>(
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: EffectDomainProcessorCacheKey,
    mut processor: F,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
where
    F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
{
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_rgba_f32_with_domain_processor(
        input,
        compiled,
        frame_seed,
        domain_cache_key,
        &mut processor,
        &mut crate::EffectProcessorControl::uncancelled(),
    )
}

/// RGB conversion borrowed from one execution owner's color runtime.
/// Runs on the calling thread; cache identity is supplied separately by the
/// caller that owns the compiled graph and complete color configuration.
pub type EffectDomainProcessor<'a> =
    dyn FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String> + 'a;

/// Cold admission and per-node pixel reservations for the scalar buffer pool.
fn scalar_processor_reservations(
    compiled: &CompiledEffectGraph,
    width: u32,
    height: u32,
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    enforce_budget: bool,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<Option<Vec<usize>>, EffectFloatExecutionError> {
    let budget = scope.working_bytes;
    let (resident_instances, resident_bytes) = scope.bank.counts();
    let has_factory = compiled.schedule().ordered_nodes.iter().any(|id| {
        compiled.graph().node(*id).is_some_and(|node| matches!(&node.kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::Custom { processor: Some(binding), .. }, .. }
            | EffectGraphNodeKind::DomainEffect { op: EffectRenderOp::Custom { processor: Some(binding), .. }, .. }
            | EffectGraphNodeKind::CustomSource { op: EffectRenderOp::Custom { processor: Some(binding), .. }, .. }
            if binding.float32_factory().is_some()))
    });
    let raster_reservations = if compiled.auxiliary_inputs().is_empty()
        && !compiled.has_auxiliary_effects()
        && !compiled.has_raster_growth()
    {
        None
    } else {
        Some(crate::float_working_set::reservations(
            compiled,
            crate::EffectFrameExtent::new(width, height),
            &auxiliary
                .iter()
                .map(|input| (input.slot, input.raster.frame.extent()))
                .collect::<Vec<_>>(),
            control,
        )?)
    };
    if !has_factory && resident_instances == 0 && !enforce_budget && raster_reservations.is_none() {
        // A completed or evicted processor can leave a bank-wide allocation
        // without an instance. Only bypass admission once the bank is empty.
        if resident_bytes == 0 || scope.bank.release_shared_backing() {
            return Ok(None);
        }
    }
    // The entire route is checked before its first stateful callback. Slot or
    // metadata refusal must never execute a prefix and then replay it elsewhere.
    let feedback_route_bytes = scalar_feedback_route_bytes(compiled, scope, control)?;
    let frame_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(std::mem::size_of::<[f32; 4]>());
    let mut remaining = compiled.node_use_counts().clone();
    let mut pooled = 0usize;
    let mut allocated = 0usize;
    let mut reservations = Vec::with_capacity(compiled.schedule().ordered_nodes.len());
    for (step, id) in compiled.schedule().ordered_nodes.iter().enumerate() {
        scalar_checkpoint(control)?;
        let node = compiled
            .graph()
            .node(*id)
            .ok_or(EffectFloatExecutionError::MissingOutput { node_id: *id })?;
        let inputs = node.input_ids();
        let sequential_overlays = matches!(node.kind, EffectGraphNodeKind::MultiInput { .. });
        for (index, input) in inputs.iter().enumerate() {
            let uses = remaining
                .get_mut(input)
                .ok_or(EffectFloatExecutionError::MissingOutput { node_id: *input })?;
            *uses = uses
                .checked_sub(1)
                .ok_or(EffectFloatExecutionError::MissingOutput { node_id: *input })?;
            if *uses > 0 {
                if pooled > 0 {
                    pooled -= 1;
                } else {
                    allocated = allocated.saturating_add(1);
                }
            }
            // The executor releases each multi-input overlay immediately.
            if sequential_overlays && index > 0 {
                pooled = pooled.saturating_add(1);
            }
        }
        let node_extent = raster_reservations
            .as_ref()
            .map_or(crate::EffectFrameExtent::new(width, height), |values| {
                values[step].1
            });
        let (scratch_frames, processor_bytes, key) = match &node.kind {
            EffectGraphNodeKind::Source => {
                if pooled > 0 {
                    pooled -= 1;
                } else {
                    allocated = allocated.saturating_add(1);
                }
                (0, 0, "source")
            }
            EffectGraphNodeKind::CustomSource { op, .. } => {
                if pooled > 0 {
                    pooled -= 1;
                } else {
                    allocated = allocated.saturating_add(1);
                }
                let bytes = crate::processor_residency::frame_processor_charge(
                    op,
                    width,
                    height,
                    control.processor_parallelism(),
                )
                .map_err(EffectFloatExecutionError::CustomProcessor)?;
                let key = match op {
                    EffectRenderOp::Custom { key, .. } => key.as_str(),
                    _ => "invalid_source",
                };
                (0, bytes, key)
            }
            EffectGraphNodeKind::MaskSource { .. } => {
                allocated = allocated.saturating_add(1);
                (0, 0, "mask")
            }
            EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => {
                let bytes = crate::processor_residency::frame_processor_charge(
                    op,
                    width,
                    height,
                    control.processor_parallelism(),
                )
                .map_err(EffectFloatExecutionError::CustomProcessor)?;
                let key = match op {
                    EffectRenderOp::Custom { key, .. } => key.as_str(),
                    _ => "builtin",
                };
                (
                    crate::adjustment::render_op_f32_scratch_frames(op),
                    bytes.saturating_add(crate::adjustment::render_op_tile_scratch_bytes(
                        op,
                        node_extent.width(),
                        node_extent.height(),
                    )),
                    key,
                )
            }
            _ => (0, 0, "join"),
        };
        let mask_bytes = if matches!(node.kind, EffectGraphNodeKind::MaskSource { .. }) {
            // Only this raster lives during scalar mask evaluation. The set
            // estimate bounds its geometry and row workspace without allocation.
            let estimate = || -> Result<usize, crate::MaskRasterError> {
                Ok(
                    crate::mask_raster::PreparedMaskRasterSet::required_retained_bytes(
                        compiled.graph(),
                    )?
                    .saturating_add(
                        crate::mask_raster::PreparedMaskRasterSet::required_max_scratch_bytes(
                            compiled.graph(),
                        )?,
                    ),
                )
            };
            estimate().map_err(|source| EffectFloatExecutionError::MaskRasterFailed {
                node_id: *id,
                source,
            })?
        } else {
            0
        };
        let occupied = allocated
            .saturating_add(scratch_frames)
            .saturating_mul(frame_bytes)
            .saturating_add(mask_bytes);
        let occupied = raster_reservations.as_ref().map_or(occupied, |values| values[step].0);
        let required =
            occupied.saturating_add(processor_bytes).saturating_add(feedback_route_bytes);
        if raster_reservations.is_some() && required > budget {
            return Err(EffectFloatExecutionError::AuxiliaryInput(
                EffectExecutionError::AuxiliaryWorkingSetBudgetExceeded {
                    required_bytes: required,
                    budget_bytes: budget,
                },
            ));
        }
        if enforce_budget && required > budget {
            return Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: budget,
            });
        }
        if has_factory && required > budget {
            return Err(EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::CustomProcessorBudgetExceeded {
                    key: key.to_owned(),
                    required_bytes: required,
                    budget_bytes: budget,
                },
            ));
        }
        reservations.push(occupied);
        if inputs.len() > 1 && !sequential_overlays {
            pooled = pooled.saturating_add(inputs.len() - 1);
        }
    }
    Ok(Some(reservations))
}

fn scalar_feedback_route_bytes(
    compiled: &CompiledEffectGraph,
    scope: &crate::processor_residency::FloatProcessorExecution<'_>,
    control: &crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectFloatExecutionError> {
    let requirements = crate::EffectProcessorFeedbackRequirements::for_compiled_graph(compiled);
    let feedback_count = control.feedback_count().saturating_add(requirements.occurrences());
    if feedback_count > crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS {
        return Err(EffectFloatExecutionError::CustomProcessor(
            EffectExecutionError::ProcessorFeedbackCapacityExceeded {
                limit: crate::EFFECT_PROCESSOR_FEEDBACK_SLOTS,
            },
        ));
    }
    Ok(control
        .feedback_route_bytes(requirements.maximum_owned_bytes(), feedback_count != 0)
        .saturating_sub(scope.feedback_base_bytes))
}

fn validate_float_auxiliary_inputs(
    compiled: &CompiledEffectGraph,
    inputs: &[crate::AuxiliaryFloatInput<'_>],
    primary_extent: crate::EffectFrameExtent,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<Option<EffectInputContentFingerprint>, EffectFloatExecutionError> {
    let invalid = |slot, reason| {
        EffectFloatExecutionError::AuxiliaryInput(EffectExecutionError::InvalidAuxiliaryFrame {
            slot,
            reason,
        })
    };
    for binding in inputs {
        if !compiled.auxiliary_inputs().iter().any(|spec| spec.slot() == binding.slot) {
            return Err(invalid(binding.slot, "undeclared_slot"));
        }
    }
    if compiled.auxiliary_inputs().is_empty() {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-auxiliary.f32.v2");
    let mut planes = HashMap::new();
    for spec in compiled.auxiliary_inputs() {
        let mut matches = inputs.iter().filter(|binding| binding.slot == spec.slot());
        let binding = matches.next().ok_or_else(|| {
            EffectFloatExecutionError::AuxiliaryInput(EffectExecutionError::AuxiliaryFrameMissing {
                slot: spec.slot(),
            })
        })?;
        if matches.next().is_some() {
            return Err(invalid(spec.slot(), "duplicate_slot"));
        }
        let raster = binding.raster;
        if raster.frame.format() != spec.format() {
            return Err(invalid(spec.slot(), "format_mismatch"));
        }
        if raster.frame.extent().is_empty() {
            return Err(invalid(spec.slot(), "empty_extent"));
        }
        if raster.policy.resolution() == crate::AuxiliaryResolution::MatchPrimary
            && raster.frame.extent() != primary_extent
        {
            return Err(invalid(spec.slot(), "resolution_mismatch"));
        }
        if raster.transform.iter().any(|value| !value.is_finite()) {
            return Err(invalid(spec.slot(), "nonfinite_transform"));
        }
        hasher.update(spec.slot().to_le_bytes());
        hasher.update(raster.frame.extent().width().to_le_bytes());
        hasher.update(raster.frame.extent().height().to_le_bytes());
        hasher.update([raster.policy.resolution().identity_code()]);
        for value in raster.transform {
            hasher.update(value.to_bits().to_le_bytes());
        }
        let sampling = raster.frame.sampling();
        let aspect = sampling.sample_aspect_ratio();
        hasher.update(aspect.numerator().to_le_bytes());
        hasher.update(aspect.denominator().to_le_bytes());
        for scale in sampling.render_scale() {
            hasher.update(scale.num.to_le_bytes());
            hasher.update(scale.den.to_le_bytes());
        }
        let pixels = raster.frame.pixels();
        let key = (
            pixels.as_ptr(),
            pixels.len(),
            raster.frame.extent(),
            raster.frame.format(),
        );
        let digest = match planes.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                raster.frame.validate_controlled(&mut || scalar_checkpoint(control))?;
                let mut plane = Sha256::new();
                for chunk in pixels.chunks(4096) {
                    scalar_checkpoint(control)?;
                    for pixel in chunk {
                        for value in pixel {
                            plane.update(value.to_bits().to_le_bytes());
                        }
                    }
                }
                *entry.insert(EffectInputContentFingerprint::from(plane.finalize()))
            }
        };
        hasher.update(digest);
    }
    Ok(Some(hasher.finalize().into()))
}

fn scalar_checkpoint(
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<(), EffectFloatExecutionError> {
    control
        .checkpoint()
        .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
}

fn scalar_mask_error(
    node_id: EffectGraphNodeId,
    error: crate::mask_raster::ControlledMaskRasterError<EffectFloatExecutionError>,
) -> EffectFloatExecutionError {
    match error {
        crate::mask_raster::ControlledMaskRasterError::Raster(source) => {
            EffectFloatExecutionError::MaskRasterFailed { node_id, source }
        }
        crate::mask_raster::ControlledMaskRasterError::Checkpoint(error) => error,
    }
}

pub(crate) fn finish_scalar_attempt<T>(
    session: &mut EffectExecutionSession,
    control: &mut crate::EffectProcessorControl<'_>,
    result: Result<T, EffectFloatExecutionError>,
) -> Result<T, EffectFloatExecutionError> {
    // Do not overwrite a completed plugin fault with a later owner stop.
    // Successful output still needs its last publication checkpoint.
    let stopped = if result.is_ok() {
        control.checkpoint().err()
    } else {
        control.stop_reason()
    };
    if let Some(reason) = stopped {
        session.processors.retire_after_stop(reason);
        return Err(EffectFloatExecutionError::Stopped { reason });
    }
    if result.is_err() {
        session.processors.abort_sequential();
    }
    result
}

// A zero-input node has no incoming alpha association. In an image-processing
// graph its staging request comes from its own retained declaration, not the
// unrelated external Source. Prefer the native Float associations without
// converting any pixels; the provider must still report a valid actual output.
// The explicit source-free generate entry instead keeps the caller's exact
// requested representation and rejects it before provider work if unsupported.
pub(crate) fn source_staging_format(
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
    target: crate::EffectValueFormat,
    allow_alpha_adaptation: bool,
) -> Result<crate::EffectValueFormat, EffectFloatExecutionError> {
    use mondrian_core::ColorFrameAlpha;
    let contract = compiled
        .graph()
        .node(node_id)
        .and_then(|node| match &node.kind {
            EffectGraphNodeKind::CustomSource {
                op: EffectRenderOp::Custom { processor: Some(binding), .. },
                ..
            } => binding.image_source_contract(),
            _ => None,
        })
        .or_else(|| compiled.node_alpha_contract(node_id));
    // A named-image provider's contract can also describe its incoming slots;
    // this staging decision concerns only the declared zero-input outputs.
    let requested = if allow_alpha_adaptation {
        [
            ColorFrameAlpha::StraightFloat,
            ColorFrameAlpha::PremultipliedFloat,
            ColorFrameAlpha::Opaque,
            ColorFrameAlpha::StraightCoverage,
            ColorFrameAlpha::PremultipliedCoverage,
        ]
        .into_iter()
        .find(|alpha| contract.is_some_and(|contract| contract.source_outputs().contains(*alpha)))
    } else {
        Some(target.alpha()).filter(|alpha| {
            contract.is_some_and(|contract| contract.source_outputs().contains(*alpha))
        })
    };
    requested
        .map(|alpha| target.with_alpha(alpha))
        .ok_or_else(|| unsupported_float_graph_node(node_id, "source_output_format_not_admitted"))
}

#[allow(clippy::too_many_arguments)]
fn apply_compiled_effect_graph_rgba_f32_inner(
    session: &mut EffectExecutionSession,
    input: Option<crate::EffectFloatFrameView<'_>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
    processor: Option<&mut EffectDomainProcessor<'_>>,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    if let Some(processor) = processor {
        return control.with_borrowed_domain_processor(processor, |control| {
            apply_compiled_effect_graph_rgba_f32_inner(
                session,
                input,
                extent,
                format,
                sampling,
                compiled,
                frame_seed,
                domain_cache_key,
                None,
                auxiliary,
                control,
            )
        });
    }
    let auxiliary_fingerprint =
        validate_float_auxiliary_inputs(compiled, auxiliary, extent, control)?;
    let reservations = match prepare_scalar_float_input(
        &mut session.processor_execution(),
        input,
        extent,
        format,
        sampling,
        compiled,
        control.resolves_domain_processor(),
        false,
        auxiliary,
        control,
    )? {
        ScalarFloatPreparation::Complete(output) => return Ok(output),
        ScalarFloatPreparation::Execute(reservations) => reservations,
    };
    // An inherited converter has no scalar cache identity of its own. Only an
    // explicit complete key can authorize caching a graph that converts RGB.
    if let Some(cached) = input.filter(|_| !control.uses_input_service()).and_then(|input| {
        get_cached_effect_output_f32_with_auxiliary(
            session,
            input,
            compiled,
            frame_seed,
            domain_cache_key,
            auxiliary_fingerprint,
        )
    }) {
        scalar_checkpoint(control)?;
        return Ok(cached);
    }

    // Cache ownership stays with the Session. Pixel execution borrows only
    // its existing bank, so nested input work can use this same kernel without
    // constructing another Session or changing cache/generation authority.
    let output = execute_scalar_float_graph_on_bank(
        &mut session.processor_execution(),
        input.map(ScalarImageInput::Viewport),
        extent,
        format,
        sampling,
        compiled,
        frame_seed,
        reservations.as_deref(),
        ScalarImageMode::Viewport,
        crate::EffectProcessorInputRegion::FullFrame,
        auxiliary,
        &mut 0,
        control,
    )?
    .into_image()
    .into_image()
    .expect("viewport kernel returns a raster")
    .0;
    // Only the final value is needed while making an optional cache copy.
    // Auxiliary compositor admission used the cold raster peak, so optional
    // retention must not raise that peak even with a larger local grant.
    let cache_copy_working_bytes = output
        .retained_bytes()
        .saturating_add(output.pixels().len().saturating_mul(std::mem::size_of::<[f32; 4]>()));
    if let Some(input) = input.filter(|_| {
        !control.uses_input_service()
            && cache_copy_working_bytes <= session.max_working_bytes()
            && session.admits_float_output_cache_copy(&output)
            && ((compiled.auxiliary_inputs().is_empty() && !compiled.has_auxiliary_effects())
                || cache_copy_working_bytes
                    <= reservations
                        .as_ref()
                        .and_then(|values| values.iter().max())
                        .copied()
                        .unwrap_or(0))
    }) {
        put_cached_effect_output_f32(
            session,
            input,
            compiled,
            frame_seed,
            domain_cache_key,
            auxiliary_fingerprint,
            &output,
        );
    }
    Ok(output)
}

enum ScalarFloatPreparation {
    Complete(crate::EffectFloatFrame),
    Execute(Option<Vec<usize>>),
}

#[allow(clippy::too_many_arguments)]
fn prepare_scalar_float_input(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<crate::EffectFloatFrameView<'_>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    domain_processor_available: bool,
    enforce_budget: bool,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<ScalarFloatPreparation, EffectFloatExecutionError> {
    let width = extent.width();
    let height = extent.height();
    if let Some(input) = input {
        input.validate_controlled(&mut || scalar_checkpoint(control))?;
    }
    scalar_checkpoint(control)?;
    if format.precision() != crate::EffectWorkingPrecision::Float32 {
        return Err(
            crate::EffectFloatFrameError::WrongPrecision { precision: format.precision() }.into(),
        );
    }
    let required_len = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| unsupported_float_graph_node(EffectGraphNodeId(0), "extent_overflow"))?;
    required_len
        .checked_mul(std::mem::size_of::<[f32; 4]>())
        .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
    for id in &compiled.schedule().ordered_nodes {
        if compiled
            .graph()
            .node(*id)
            .is_some_and(|node| matches!(node.kind, EffectGraphNodeKind::CustomSource { .. }))
        {
            source_staging_format(compiled, *id, format, input.is_some())?;
        }
    }
    let external_source = compiled.schedule().ordered_nodes.iter().find_map(|id| {
        compiled
            .graph()
            .node(*id)
            .filter(|node| matches!(node.kind, EffectGraphNodeKind::Source))
            .map(|node| node.id)
    });
    if let Some(id) = external_source {
        let source = input
            .ok_or_else(|| unsupported_float_graph_node(id, "external_source_requires_image"))?;
        if source.format().domain() != crate::EffectColorDomain::SceneLinearRgb {
            return Err(EffectFloatExecutionError::FrameContract(
                crate::EffectFloatFrameError::FormatMismatch {
                    expected: source.format().with_domain(crate::EffectColorDomain::SceneLinearRgb),
                    actual: source.format(),
                },
            ));
        }
    }
    validate_float_effect_graph(compiled, domain_processor_available)?;
    if required_len == 0 {
        // Empty unary behavior stays a copy; zero-input native extents reject.
        return input
            .ok_or_else(|| {
                unsupported_float_graph_node(EffectGraphNodeId(0), "empty_source_extent")
            })?
            .to_owned()
            .map(ScalarFloatPreparation::Complete)
            .map_err(EffectFloatExecutionError::FrameContract);
    }
    admit_image_scale(compiled.image_scale_requirement(), sampling)
        .map_err(EffectFloatExecutionError::CustomProcessor)?;
    if enforce_budget {
        let frame_bytes = required_len.saturating_mul(std::mem::size_of::<[f32; 4]>());
        if frame_bytes > scope.working_bytes {
            return Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: frame_bytes,
                budget_bytes: scope.working_bytes,
            });
        }
    }
    let reservations = scalar_processor_reservations(
        compiled,
        width,
        height,
        scope,
        enforce_budget,
        auxiliary,
        control,
    )?;
    if let Some(reservations) = &reservations {
        // Shared owner resources may serve another clip later in this frame.
        // Keep only the siblings that fit beside this graph's cold pixel peak,
        // including identity/cache copies. Optional retention cannot deny a
        // built-in-only invocation that has no native admission requirement.
        let occupied = reservations.iter().copied().max().unwrap_or(0);
        scope.admit_working(occupied)?;
    }
    if compiled.graph().is_identity() {
        let input = input.ok_or_else(|| {
            unsupported_float_graph_node(EffectGraphNodeId(0), "identity_requires_image")
        })?;
        let output = crate::EffectFloatFrame::from_validated_parts(
            input.extent(),
            input.format(),
            input.sampling(),
            input.pixels().to_vec(),
        );
        scalar_checkpoint(control)?;
        return Ok(ScalarFloatPreparation::Complete(output));
    }
    Ok(ScalarFloatPreparation::Execute(reservations))
}

/// Current-frame upstream value on the waiting invocation's original bank.
/// No Session, generation change or cache read/publication occurs here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_borrowed_scalar_input_on_bank(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<crate::EffectFloatFrameView<'_>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    peak_working_bytes: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    let reservations = match prepare_scalar_float_input(
        scope,
        input,
        extent,
        format,
        sampling,
        compiled,
        control.resolves_domain_processor(),
        true,
        auxiliary,
        control,
    )? {
        ScalarFloatPreparation::Complete(output) => {
            *peak_working_bytes = (*peak_working_bytes).max(output.retained_bytes());
            return Ok(output);
        }
        ScalarFloatPreparation::Execute(reservations) => reservations,
    };
    execute_scalar_float_graph_on_bank(
        scope,
        input.map(ScalarImageInput::Viewport),
        extent,
        format,
        sampling,
        compiled,
        frame_seed,
        reservations.as_deref(),
        ScalarImageMode::Viewport,
        crate::EffectProcessorInputRegion::FullFrame,
        auxiliary,
        peak_working_bytes,
        control,
    )
    .map(|value| value.into_image().into_image().expect("viewport kernel returns a raster").0)
}

/// Complete-image entry into the original scalar schedule. The caller's bank
/// loan already excludes external backing. This preflights graph structure and
/// feedback, then admits actual per-node allocation without any replay.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_borrowed_scalar_image_on_bank(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<crate::EffectFloatImageView<'_>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    coverage: crate::EffectProcessorInputRegion,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    peak: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatImageOutput, EffectFloatExecutionError> {
    execute_borrowed_scalar_image_input_on_bank(
        scope,
        input.map(ScalarImageInput::Complete),
        extent,
        format,
        sampling,
        compiled,
        frame_seed,
        coverage,
        auxiliary,
        peak,
        control,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_borrowed_scalar_image_from_frame_on_bank(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: crate::EffectFloatFrameView<'_>,
    layout: Option<crate::EffectFloatImageLayout>,
    nominal_extent: crate::EffectFrameExtent,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    coverage: crate::EffectProcessorInputRegion,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    peak: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatImageOutput, EffectFloatExecutionError> {
    let input = if let Some(layout) = layout {
        if layout.raster().map(|(extent, _)| extent) != Some(input.extent()) {
            return Err(crate::EffectFloatFrameError::RasterLayoutMismatch {
                expected: layout.raster().map(|(extent, _)| extent),
                actual: input.extent(),
            }
            .into());
        }
        validate_scalar_image_input(
            Some(layout),
            nominal_extent,
            input.format(),
            input.sampling(),
            control,
        )?;
        ScalarImageInput::Complete(crate::EffectFloatImageView::borrowed(layout, Some(input))?)
    } else {
        ScalarImageInput::Viewport(input)
    };
    let frame = input.frame().expect("borrowed raster has pixels");
    execute_borrowed_scalar_image_input_on_bank(
        scope,
        Some(input),
        nominal_extent,
        frame.format(),
        frame.sampling(),
        compiled,
        frame_seed,
        coverage,
        auxiliary,
        peak,
        control,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_borrowed_scalar_image_input_on_bank(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<ScalarImageInput<'_>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    coverage: crate::EffectProcessorInputRegion,
    auxiliary: &[crate::AuxiliaryFloatInput<'_>],
    peak: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatImageOutput, EffectFloatExecutionError> {
    let layout = input.map(ScalarImageInput::layout).transpose()?;
    validate_scalar_image_input(layout, extent, format, sampling, control)?;
    if let Some(frame) = input.and_then(ScalarImageInput::frame) {
        frame.validate_controlled(&mut || scalar_checkpoint(control))?;
    }
    prepare_scalar_image_graph(
        scope,
        layout,
        format,
        sampling,
        compiled,
        ScalarImageMode::Complete,
        control,
    )?;
    // Dynamic allocation cannot be guessed from the nominal viewport. Structure
    // and feedback are preflighted once; every actual live backing is admitted
    // before allocation/invocation. A late refusal never replays this schedule.
    execute_scalar_float_graph_on_bank(
        scope,
        input,
        extent,
        format,
        sampling,
        compiled,
        frame_seed,
        None,
        ScalarImageMode::Complete,
        coverage,
        auxiliary,
        peak,
        control,
    )
    .map(FloatProcessorImageResult::into_output)
}

fn validate_scalar_image_input(
    input: Option<crate::EffectFloatImageLayout>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<(), EffectFloatExecutionError> {
    scalar_checkpoint(control)?;
    if extent.width() == 0 || extent.height() == 0 {
        return Err(crate::EffectFloatFrameError::ExtentOverflow.into());
    }
    if format.precision() != EffectWorkingPrecision::Float32 {
        return Err(
            crate::EffectFloatFrameError::WrongPrecision { precision: format.precision() }.into(),
        );
    }
    if let Some(layout) = input {
        if layout.format() != format {
            return Err(crate::EffectFloatFrameError::FormatMismatch {
                expected: format,
                actual: layout.format(),
            }
            .into());
        }
        if layout.sampling() != sampling {
            return Err(crate::EffectFloatFrameError::SamplingMismatch {
                expected: sampling,
                actual: layout.sampling(),
            }
            .into());
        }
    }
    Ok(())
}

fn prepare_scalar_image_graph(
    scope: &crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<crate::EffectFloatImageLayout>,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    mode: ScalarImageMode,
    control: &crate::EffectProcessorControl<'_>,
) -> Result<(), EffectFloatExecutionError> {
    for id in &compiled.schedule().ordered_nodes {
        let node = compiled
            .graph()
            .node(*id)
            .ok_or(EffectFloatExecutionError::MissingOutput { node_id: *id })?;
        match node.kind {
            EffectGraphNodeKind::CustomSource { .. } => {
                source_staging_format(compiled, *id, format, input.is_some())?;
            }
            EffectGraphNodeKind::Source => {
                let input = input.ok_or_else(|| {
                    unsupported_float_graph_node(*id, "external_source_requires_image")
                })?;
                if input.format().domain() != crate::EffectColorDomain::SceneLinearRgb {
                    return Err(crate::EffectFloatFrameError::FormatMismatch {
                        expected: format.with_domain(crate::EffectColorDomain::SceneLinearRgb),
                        actual: format,
                    }
                    .into());
                }
            }
            _ => {}
        }
    }
    if mode != ScalarImageMode::Viewport
        && control.is_processor_input_call()
        && compiled.execution_envelope().requires_continuity_session()
    {
        scope
            .bank
            .admit_input_image_graph(compiled, control.sequential_scope())
            .map_err(EffectFloatExecutionError::ExecutionContract)?;
        validate_float_effect_domain(
            compiled,
            mode == ScalarImageMode::Layout || control.resolves_domain_processor(),
        )?;
        validate_float_effect_graph_shape(compiled)?;
    } else if mode == ScalarImageMode::Complete && !control.is_processor_input_call() {
        if control.allows_interactive_preview() {
            scope.bank.admit_interactive_preview_image_graph(compiled)
        } else {
            scope.bank.admit_complete_image_graph(compiled, control.sequential_scope())
        }
        .map_err(EffectFloatExecutionError::ExecutionContract)?;
        validate_float_effect_domain(compiled, control.resolves_domain_processor())?;
        validate_float_effect_graph_shape(compiled)?;
    } else {
        validate_float_effect_graph(
            compiled,
            mode == ScalarImageMode::Layout || control.resolves_domain_processor(),
        )?;
    }
    admit_image_scale(compiled.image_scale_requirement(), sampling)
        .map_err(EffectFloatExecutionError::CustomProcessor)?;
    let feedback = scalar_feedback_route_bytes(compiled, scope, control)?;
    if feedback > scope.working_bytes {
        return Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
            required_bytes: feedback,
            budget_bytes: scope.working_bytes,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn query_borrowed_scalar_image_layout_on_bank(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<crate::EffectFloatImageLayout>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    peak: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatImageLayout, EffectFloatExecutionError> {
    validate_scalar_image_input(input, extent, format, sampling, control)?;
    prepare_scalar_image_graph(
        scope,
        input,
        format,
        sampling,
        compiled,
        ScalarImageMode::Layout,
        control,
    )?;
    image_layout::validate_queries(compiled)?;
    execute_scalar_float_graph_on_bank(
        scope,
        input.map(ScalarImageInput::Layout),
        extent,
        format,
        sampling,
        compiled,
        frame_seed,
        None,
        ScalarImageMode::Layout,
        crate::EffectProcessorInputRegion::FullFrame,
        &[],
        peak,
        control,
    )
    .map(FloatProcessorImageResult::into_layout)
}

#[allow(clippy::too_many_arguments)]
fn execute_scalar_float_graph_on_bank<'a>(
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    input: Option<ScalarImageInput<'a>>,
    extent: crate::EffectFrameExtent,
    format: crate::EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    reservations: Option<&[usize]>,
    mode: ScalarImageMode,
    coverage: crate::EffectProcessorInputRegion,
    auxiliary: &'a [crate::AuxiliaryFloatInput<'a>],
    peak_working_bytes: &mut usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<FloatProcessorImageResult, EffectFloatExecutionError> {
    use image_values::{map_frame, ScalarImageJoin};
    let metadata_bytes = if mode == ScalarImageMode::Layout {
        ScalarImageBuffers::layout_working_bytes(
            compiled.graph().nodes.len(),
            compiled.node_use_counts().len(),
        )
    } else {
        0
    };
    if mode == ScalarImageMode::Layout {
        let required =
            metadata_bytes.saturating_add(scalar_feedback_route_bytes(compiled, scope, control)?);
        if required > scope.working_bytes {
            return Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: required,
                budget_bytes: scope.working_bytes,
            });
        }
        scope.admit_working(required)?;
    }
    let mut buffers = ScalarImageBuffers::new(
        compiled.graph().nodes.len(),
        mode != ScalarImageMode::Viewport || reservations.is_some(),
        metadata_bytes,
    )?;
    let mut remaining_uses = HashMap::new();
    remaining_uses.try_reserve(compiled.node_use_counts().len()).map_err(|_| {
        crate::EffectFloatFrameError::AllocationUnavailable {
            required_bytes: ScalarImageBuffers::layout_working_bytes(
                0,
                compiled.node_use_counts().len(),
            ),
        }
    })?;
    remaining_uses.extend(compiled.node_use_counts().iter().map(|(id, uses)| (*id, *uses)));
    if mode == ScalarImageMode::Layout {
        buffers.admit(0, scope, peak_working_bytes, control)?;
    }
    for (step, node_id) in compiled.schedule().ordered_nodes.iter().enumerate() {
        scalar_checkpoint(control)?;
        if let Some(reservations) = reservations {
            scope.admit_working(reservations[step])?;
            *peak_working_bytes = (*peak_working_bytes)
                .max(reservations[step].saturating_add(scope.feedback_bytes(control)));
        }
        let node = compiled
            .graph()
            .node(*node_id)
            .ok_or_else(|| unsupported_float_graph_node(*node_id, "missing"))?;
        // Only the final output can bypass the complete-value buffers. Other
        // nodes still feed the compiled schedule and its original use counts.
        let terminal_coverage = if coverage != crate::EffectProcessorInputRegion::FullFrame
            && step + 1 == compiled.schedule().ordered_nodes.len()
            && compiled.graph().output == Some(*node_id)
            && !image_domain_transition_reads_pixels(compiled, None, *node_id)
        {
            coverage
        } else {
            crate::EffectProcessorInputRegion::FullFrame
        };
        let output = if mode == ScalarImageMode::Layout {
            ScalarImageValue::Layout(image_layout::node_layout(
                node,
                input,
                extent,
                format,
                sampling,
                compiled,
                frame_seed,
                &mut buffers,
                &mut remaining_uses,
                scope,
                peak_working_bytes,
                auxiliary,
                control,
            )?)
        } else if mode == ScalarImageMode::Complete
            && matches!(node.kind, EffectGraphNodeKind::Source)
        {
            let input = input.ok_or_else(|| {
                unsupported_float_graph_node(node.id, "external_source_requires_image")
            })?;
            let source = match input {
                ScalarImageInput::Complete(image) => image,
                ScalarImageInput::Viewport(frame) => {
                    let layout = input.layout()?.with_support(
                        image_values::rectangular_support(extent, [0, 0], extent, sampling)?,
                    )?;
                    crate::EffectFloatImageView::borrowed(layout, Some(frame))?
                }
                ScalarImageInput::Layout(_) => {
                    return Err(unsupported_float_graph_node(
                        node.id,
                        "layout_has_no_pixels",
                    ));
                }
            };
            ScalarImageValue::Borrowed(source)
        } else if let EffectGraphNodeKind::ExternalInput { slot, .. } = &node.kind {
            let binding = auxiliary.iter().find(|binding| binding.slot == *slot).ok_or(
                EffectFloatExecutionError::AuxiliaryInput(
                    EffectExecutionError::AuxiliaryFrameMissing { slot: *slot },
                ),
            )?;
            let frame = binding.raster.frame;
            let layout = crate::EffectFloatImageLayout::new(
                Some((frame.extent(), [0, 0])),
                frame.format(),
                frame.sampling(),
            )?;
            ScalarImageValue::Borrowed(crate::EffectFloatImageView::borrowed(layout, Some(frame))?)
        } else {
            ScalarImageValue::Image(match &node.kind {
                EffectGraphNodeKind::Source => {
                    let input = input.ok_or_else(|| {
                        unsupported_float_graph_node(node.id, "external_source_requires_image")
                    })?;
                    buffers.duplicate(input, 0, scope, peak_working_bytes, control)?
                }
                EffectGraphNodeKind::CustomSource { op, domain_contract } => {
                    let requested =
                        source_staging_format(compiled, node.id, format, input.is_some())?
                            .with_domain(domain_contract.output);
                    if mode == ScalarImageMode::Complete && custom_image_output(op) {
                        buffers.admit(0, scope, peak_working_bytes, control)?;
                        let held = buffers.bytes();
                        let (value, processor_bytes) = scope
                            .invoke_image(
                                compiled,
                                node.id,
                                None,
                                extent,
                                requested,
                                sampling,
                                frame_seed,
                                Some(terminal_coverage),
                                None,
                                held,
                                control,
                            )
                            .map_err(EffectFloatExecutionError::CustomProcessor)?;
                        *peak_working_bytes = (*peak_working_bytes).max(
                            held.saturating_add(scope.feedback_bytes(control))
                                .saturating_add(processor_bytes),
                        );
                        match value.into_output() {
                            crate::EffectFloatImageOutput::Complete(image) => image,
                            crate::EffectFloatImageOutput::Region(image) => {
                                scalar_checkpoint(control)?;
                                return Ok(FloatProcessorImageResult::Output(
                                    crate::EffectFloatImageOutput::Region(image),
                                ));
                            }
                        }
                    } else {
                        let len = (extent.width() as usize)
                            .checked_mul(extent.height() as usize)
                            .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                        let mut pixels =
                            buffers.allocate(len, 0, scope, peak_working_bytes, control)?;
                        let builtin_noise = matches!(op, EffectRenderOp::FractalNoise { .. });
                        if builtin_noise {
                            for chunk in pixels.chunks_mut(4096) {
                                scalar_checkpoint(control)?;
                                chunk.fill([0.0, 0.0, 0.0, 1.0]);
                            }
                        }
                        let mut frame = crate::EffectFloatFrame::from_validated_parts(
                            extent, requested, sampling, pixels,
                        );
                        let held = buffers.bytes().saturating_add(frame.retained_bytes());
                        let processor_bytes = if builtin_noise {
                            let region = crate::adjustment::EffectRasterRegion::complete_image(
                                extent.width(),
                                extent.height(),
                                [0, 0],
                                frame.width(),
                                frame.height(),
                            );
                            if !crate::adjustment::apply_render_op_f32_region_controlled(
                                frame.allocation_mut(),
                                region,
                                sampling,
                                op,
                                frame_seed,
                                &mut || scalar_checkpoint(control),
                            )
                            .map_err(|error| {
                                error.into_execution_error(
                                    EffectFloatExecutionError::MaskPathStroke,
                                    EffectFloatExecutionError::ParticleSystem,
                                    EffectFloatExecutionError::OcioColorSpaceTransform,
                                    EffectFloatExecutionError::AutoCorrect,
                                    EffectFloatExecutionError::ShadowHighlight,
                                    EffectFloatExecutionError::PaintBucket,
                                    EffectFloatExecutionError::PixelPolly,
                                    EffectFloatExecutionError::BallAction,
                                    EffectFloatExecutionError::Plasma,
                                    EffectFloatExecutionError::Vegas,
                                )
                            })? {
                                return Err(unsupported_float_graph_node(
                                    node.id,
                                    "builtin_source_kernel_unavailable",
                                ));
                            }
                            frame.view().validate_controlled(&mut || scalar_checkpoint(control))?;
                            0
                        } else {
                            control
                                .with_input_stage(None, |control| {
                                    crate::adjustment::apply_custom_source_op_f32_on_bank(
                                        &mut frame, op, frame_seed, scope, held, control,
                                    )
                                })
                                .map_err(EffectFloatExecutionError::CustomProcessor)?
                        };
                        *peak_working_bytes = (*peak_working_bytes).max(
                            held.saturating_add(scope.feedback_bytes(control))
                                .saturating_add(processor_bytes),
                        );
                        let image = crate::EffectFloatImage::from_frame(frame, [0, 0])?;
                        if mode == ScalarImageMode::Complete {
                            image.with_support(image_values::rectangular_support(
                                extent,
                                [0, 0],
                                extent,
                                sampling,
                            )?)?
                        } else {
                            image
                        }
                    }
                }
                EffectGraphNodeKind::UnaryEffect { input: input_id, op }
                | EffectGraphNodeKind::DomainEffect { input: input_id, op, .. } => {
                    let complete = mode == ScalarImageMode::Complete && custom_image_output(op);
                    let domain_transition =
                        image_domain_transition_reads_pixels(compiled, Some(node.id), *input_id);
                    let value = buffers.take_value(
                        &mut remaining_uses,
                        *input_id,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    let admits_alpha = |format: crate::EffectValueFormat| {
                        matches!(op, EffectRenderOp::Custom { processor: Some(binding), .. }
                            if binding.alpha_contract().inputs().contains(format.alpha()))
                    };
                    let source = if complete
                        && !domain_transition
                        && matches!(&value, ScalarImageValue::Borrowed(_))
                        && admits_alpha(value.layout().format())
                    {
                        value
                    } else {
                        let mut image = buffers.materialize(
                            value,
                            *input_id,
                            0,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        if domain_transition {
                            image =
                                buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                        }
                        image = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *input_id,
                            image,
                            control,
                        )?;
                        if !complete {
                            image =
                                buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                        } else if !admits_alpha(image.layout().format()) {
                            image =
                                buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                            image = image_values::straight_coverage(
                                image,
                                crate::EffectAlphaConsumer::StraightCoverageOperation,
                            )?;
                        }
                        ScalarImageValue::Image(image)
                    };
                    if complete {
                        buffers.admit(
                            source.retained_bytes(),
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        let held = buffers.bytes().saturating_add(source.retained_bytes());
                        let layout = source.layout();
                        let (value, processor_bytes) = scope
                            .invoke_image(
                                compiled,
                                node.id,
                                Some(crate::EffectFloatImageInput::Complete(
                                    source.image_view().expect("rendered source value"),
                                )),
                                extent,
                                layout.format(),
                                layout.sampling(),
                                frame_seed,
                                Some(if layout.sampling() == sampling {
                                    terminal_coverage
                                } else {
                                    crate::EffectProcessorInputRegion::FullFrame
                                }),
                                None,
                                held,
                                control,
                            )
                            .map_err(EffectFloatExecutionError::CustomProcessor)?;
                        *peak_working_bytes = (*peak_working_bytes).max(
                            held.saturating_add(scope.feedback_bytes(control))
                                .saturating_add(processor_bytes),
                        );
                        if let ScalarImageValue::Image(image) = source {
                            buffers.release(image);
                        }
                        match value.into_output() {
                            crate::EffectFloatImageOutput::Complete(image) => image,
                            crate::EffectFloatImageOutput::Region(image) => {
                                scalar_checkpoint(control)?;
                                return Ok(FloatProcessorImageResult::Output(
                                    crate::EffectFloatImageOutput::Region(image),
                                ));
                            }
                        }
                    } else {
                        let ScalarImageValue::Image(mut source) = source else {
                            unreachable!("mutating graph work materializes its input");
                        };
                        if matches!(op, EffectRenderOp::Custom { .. }) {
                            let held = buffers.bytes().saturating_add(source.retained_bytes());
                            let layout = source.layout();
                            map_frame(source, layout.format(), |mut frame| {
                                let stage = control.input_stage_for(compiled, node.id);
                                let bytes = control
                                    .with_input_stage(stage, |control| {
                                        crate::adjustment::apply_custom_render_op_f32_on_bank(
                                            &mut frame, op, frame_seed, scope, held, control,
                                        )
                                    })
                                    .map_err(EffectFloatExecutionError::CustomProcessor)?;
                                *peak_working_bytes = (*peak_working_bytes).max(
                                    held.saturating_add(frame.retained_bytes())
                                        .saturating_add(scope.feedback_bytes(control))
                                        .saturating_add(bytes),
                                );
                                Ok(frame)
                            })?
                        } else {
                            source = image_values::straight_coverage(
                                source,
                                crate::EffectAlphaConsumer::StraightCoverageOperation,
                            )?;
                            let layout = source.layout();
                            let scratch = layout.pixel_bytes().saturating_mul(
                                crate::adjustment::render_op_f32_scratch_frames(op),
                            );
                            buffers.admit(
                                source.retained_bytes().saturating_add(scratch),
                                scope,
                                peak_working_bytes,
                                control,
                            )?;
                            let scalar_spatial = matches!(
                                op,
                                EffectRenderOp::GrowBounds { .. }
                                    | EffectRenderOp::DetailPreservingUpscale { .. }
                                    | EffectRenderOp::Liquify { .. }
                                    | EffectRenderOp::DeadPixelFixer { .. }
                                    | EffectRenderOp::Paint { .. }
                                    | EffectRenderOp::FilmDamage { .. }
                                    | EffectRenderOp::AdvancedLightning { .. }
                                    | EffectRenderOp::Glass { .. }
                            );
                            if scalar_spatial {
                                let old_bytes = source.retained_bytes();
                                let source_sampling = layout.sampling();
                                let source_format = layout.format();
                                let support = layout.support();
                                if let Some((frame, mut origin)) = source.into_image() {
                                    let source_extent = frame.extent();
                                    let (output, shift) = match op {
                                        EffectRenderOp::GrowBounds { grade } => {
                                            let outset = grade.output_outset();
                                            let output = crate::apply_grow_bounds_controlled(
                                                &frame, *grade, control,
                                            )?;
                                            (
                                                output,
                                                [
                                                    -(outset[0] as i32),
                                                    -(outset[1] as i32),
                                                ],
                                            )
                                        }
                                        EffectRenderOp::DetailPreservingUpscale { grade } => {
                                            let output =
                                                crate::apply_detail_preserving_upscale_controlled(
                                                    frame, *grade, control,
                                                )?;
                                            let shift = crate::EffectRasterBounds::centered_on(
                                                source_extent,
                                                output.extent(),
                                            )
                                            .map_or([0, 0], |bounds| bounds.origin());
                                            (output, shift)
                                        }
                                        EffectRenderOp::Liquify { grade } => (
                                            crate::liquify::execute_liquify_node(
                                                frame,
                                                source_extent,
                                                grade,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        EffectRenderOp::DeadPixelFixer { grade } => (
                                            crate::dead_pixel_fixer::execute_dead_pixel_node(
                                                frame,
                                                source_extent,
                                                grade,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        EffectRenderOp::Paint { grade } => (
                                            crate::paint::execute_paint_node(
                                                frame,
                                                source_extent,
                                                grade,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        EffectRenderOp::FilmDamage { grade } => (
                                            crate::film_damage::apply_film_damage_controlled(
                                                frame,
                                                source_extent,
                                                **grade,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        EffectRenderOp::AdvancedLightning { grade } => (
                                            crate::advanced_lightning::apply_advanced_lightning_controlled(
                                                frame,
                                                source_extent,
                                                **grade,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        EffectRenderOp::Glass {
                                            grade,
                                            lighting,
                                            projection,
                                        } => (
                                            crate::glass::execute_glass_node(
                                                frame,
                                                *grade,
                                                lighting.as_deref(),
                                                *projection,
                                                source_extent,
                                                None,
                                                node.id,
                                                control,
                                            )?,
                                            [0, 0],
                                        ),
                                        _ => unreachable!("checked scalar spatial operation"),
                                    };
                                    origin[0] = origin[0].saturating_add(shift[0]);
                                    origin[1] = origin[1].saturating_add(shift[1]);
                                    buffers.admit(
                                        old_bytes.saturating_add(output.retained_bytes()),
                                        scope,
                                        peak_working_bytes,
                                        control,
                                    )?;
                                    let mut image =
                                        crate::EffectFloatImage::from_frame(output, origin)?;
                                    if let Some(support) = support {
                                        image = image.with_support(support)?;
                                    }
                                    source = image;
                                } else {
                                    let mut image = crate::EffectFloatImage::empty(
                                        source_format,
                                        source_sampling,
                                    )?;
                                    if let Some(support) = support {
                                        image = image.with_support(support)?;
                                    }
                                    source = image;
                                }
                                buffers.admit(
                                    source.retained_bytes(),
                                    scope,
                                    peak_working_bytes,
                                    control,
                                )?;
                                source
                            } else {
                                let requested = layout
                                    .format()
                                    .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                                let source = map_frame(source, requested, |mut frame| {
                                    frame.set_format_after_write(requested);
                                    let (_, origin) =
                                        layout.raster().expect("nonempty local input");
                                    let region =
                                        crate::adjustment::EffectRasterRegion::complete_image(
                                            extent.width(),
                                            extent.height(),
                                            origin,
                                            frame.width(),
                                            frame.height(),
                                        );
                                    if !crate::adjustment::apply_render_op_f32_region_controlled(
                                        frame.allocation_mut(),
                                        region,
                                        sampling,
                                        op,
                                        frame_seed,
                                        &mut || scalar_checkpoint(control),
                                    )
                                    .map_err(|error| {
                                        error.into_execution_error(
                                            EffectFloatExecutionError::MaskPathStroke,
                                            EffectFloatExecutionError::ParticleSystem,
                                            EffectFloatExecutionError::OcioColorSpaceTransform,
                                            EffectFloatExecutionError::AutoCorrect,
                                            EffectFloatExecutionError::ShadowHighlight,
                                            EffectFloatExecutionError::PaintBucket,
                                            EffectFloatExecutionError::PixelPolly,
                                            EffectFloatExecutionError::BallAction,
                                            EffectFloatExecutionError::Plasma,
                                            EffectFloatExecutionError::Vegas,
                                        )
                                    })? {
                                        return Err(EffectFloatExecutionError::UnsupportedNode {
                                            node_id: node.id,
                                            reason:
                                                EffectFloatUnsupportedReason::UnsupportedRenderOp {
                                                    op: effect_render_op_name(op),
                                                },
                                        });
                                    }
                                    frame
                                        .view()
                                        .validate_controlled(&mut || scalar_checkpoint(control))?;
                                    Ok(frame)
                                })?;
                                buffers.admit(
                                    source.retained_bytes(),
                                    scope,
                                    peak_working_bytes,
                                    control,
                                )?;
                                source
                            }
                        }
                    }
                }
                EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert } => {
                    let prepared =
                        crate::mask_raster::PreparedMaskRasterSet::required_retained_bytes(
                            compiled.graph(),
                        )
                        .and_then(|bytes| {
                            Ok(bytes.saturating_add(
                        crate::mask_raster::PreparedMaskRasterSet::required_max_scratch_bytes(
                            compiled.graph(),
                        )?,
                    ))
                        })
                        .map_err(|source| {
                            EffectFloatExecutionError::MaskRasterFailed { node_id: node.id, source }
                        })?;
                    let pixel_bytes = (extent.width() as usize)
                        .saturating_mul(extent.height() as usize)
                        .saturating_mul(std::mem::size_of::<[f32; 4]>());
                    buffers.admit(
                        prepared.saturating_add(pixel_bytes),
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    let raster = crate::PreparedMaskRaster::prepare_controlled(
                        shape,
                        extent,
                        *feather,
                        *expansion,
                        *opacity,
                        &mut || scalar_checkpoint(control),
                    )
                    .map_err(|error| scalar_mask_error(node.id, error))?;
                    let mut rgba = raster
                        .rasterize_rgba_f32_controlled(
                            crate::EffectPixelRoi::new(0, 0, extent.width(), extent.height()),
                            &mut || scalar_checkpoint(control),
                        )
                        .map_err(|error| scalar_mask_error(node.id, error))?;
                    if *invert {
                        invert_alpha_mask_f32_in_place(&mut rgba);
                    }
                    let mask_format = crate::EffectValueFormat::new(
                        EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::AlphaMask,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    );
                    let image = crate::EffectFloatImage::from_frame(
                        crate::EffectFloatFrame::from_pixels(extent, mask_format, sampling, rgba)?,
                        [0, 0],
                    )?;
                    if mode == ScalarImageMode::Complete {
                        image.with_support(image_values::rectangular_support(
                            extent,
                            [0, 0],
                            extent,
                            sampling,
                        )?)?
                    } else {
                        image
                    }
                }
                EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
                    let first = inputs.first().ok_or_else(|| {
                        unsupported_float_graph_node(node.id, "multi_input_empty")
                    })?;
                    let mut result = buffers.take(
                        &mut remaining_uses,
                        *first,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    for overlay_id in &inputs[1..] {
                        let overlay = buffers.take(
                            &mut remaining_uses,
                            *overlay_id,
                            result.retained_bytes(),
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        let overlay = if image_domain_transition_reads_pixels(
                            compiled,
                            Some(node.id),
                            *overlay_id,
                        ) {
                            buffers.tighten(
                                overlay,
                                result.retained_bytes(),
                                scope,
                                peak_working_bytes,
                                control,
                            )?
                        } else {
                            overlay
                        };
                        let overlay = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *overlay_id,
                            overlay,
                            control,
                        )?;
                        result = image_values::join(
                            &mut buffers,
                            vec![result, overlay],
                            ScalarImageJoin::Blend {
                                opacity: *opacity,
                                mode: *blend_mode,
                                seed: frame_seed,
                            },
                            extent,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                    }
                    result
                }
                EffectGraphNodeKind::Blend { .. }
                | EffectGraphNodeKind::Mask { .. }
                | EffectGraphNodeKind::MaskCombine { .. }
                | EffectGraphNodeKind::MatteMix { .. } => {
                    let mut inputs: Vec<crate::EffectFloatImage> = Vec::new();
                    for id in node.input_ids() {
                        let held = inputs
                            .iter()
                            .fold(0usize, |n, image| n.saturating_add(image.retained_bytes()));
                        let image = buffers.take(
                            &mut remaining_uses,
                            id,
                            held,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        let image =
                            if image_domain_transition_reads_pixels(compiled, Some(node.id), id) {
                                buffers.tighten(image, held, scope, peak_working_bytes, control)?
                            } else {
                                image
                            };
                        let image = if matches!(node.kind, EffectGraphNodeKind::Blend { overlay, .. } if overlay == id)
                        {
                            apply_image_domain_transition(
                                compiled,
                                Some(node.id),
                                id,
                                image,
                                control,
                            )?
                        } else {
                            image
                        };
                        inputs.push(image);
                    }
                    let join = match &node.kind {
                        EffectGraphNodeKind::Blend { blend_mode, opacity, .. } => {
                            ScalarImageJoin::Blend {
                                opacity: *opacity,
                                mode: *blend_mode,
                                seed: frame_seed,
                            }
                        }
                        EffectGraphNodeKind::Mask { invert, mask_op, .. } => {
                            ScalarImageJoin::Mask { invert: *invert, op: *mask_op }
                        }
                        EffectGraphNodeKind::MaskCombine { mask_op, .. } => {
                            ScalarImageJoin::Masks(*mask_op)
                        }
                        EffectGraphNodeKind::MatteMix { amount, .. } => {
                            ScalarImageJoin::Matte { amount: *amount }
                        }
                        _ => unreachable!(),
                    };
                    image_values::join(
                        &mut buffers,
                        inputs,
                        join,
                        extent,
                        scope,
                        peak_working_bytes,
                        control,
                    )?
                }
                EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
                    let mut original_image = buffers.take(
                        &mut remaining_uses,
                        *original,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    let mut processed_image = buffers.take(
                        &mut remaining_uses,
                        *processed,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    if image_domain_transition_reads_pixels(compiled, Some(node.id), *original) {
                        original_image = buffers.tighten(
                            original_image,
                            0,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        original_image = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *original,
                            original_image,
                            control,
                        )?;
                    }
                    if image_domain_transition_reads_pixels(compiled, Some(node.id), *processed) {
                        processed_image = buffers.tighten(
                            processed_image,
                            0,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        processed_image = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *processed,
                            processed_image,
                            control,
                        )?;
                    }
                    let original_image =
                        buffers.tighten(original_image, 0, scope, peak_working_bytes, control)?;
                    let processed_image =
                        buffers.tighten(processed_image, 0, scope, peak_working_bytes, control)?;
                    let original_layout = original_image.layout();
                    let processed_layout = processed_image.layout();
                    let original_extent = original_layout
                        .raster()
                        .map(|(extent, _)| extent)
                        .unwrap_or(crate::EffectFrameExtent::new(0, 0));
                    let processed_extent = processed_layout
                        .raster()
                        .map(|(extent, _)| extent)
                        .unwrap_or(crate::EffectFrameExtent::new(0, 0));
                    if original_extent != processed_extent {
                        return Err(crate::EffectFloatFrameError::GridExtentMismatch {
                            expected: original_extent,
                            actual: processed_extent,
                        }
                        .into());
                    }
                    if original_layout.sampling() != processed_layout.sampling() {
                        return Err(crate::EffectFloatFrameError::SamplingMismatch {
                            expected: original_layout.sampling(),
                            actual: processed_layout.sampling(),
                        }
                        .into());
                    }
                    let (origin, width) = match (original_image.image(), processed_image.image()) {
                        (Some((_, origin)), Some((processed_frame, _))) => {
                            (origin, processed_frame.width() as usize)
                        }
                        _ => {
                            return Err(unsupported_float_graph_node(
                                node.id,
                                "preview_window_requires_raster",
                            ));
                        }
                    };
                    let format = original_layout
                        .format()
                        .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                    let original_image = image_values::straight_coverage(
                        original_image,
                        crate::EffectAlphaConsumer::AlphaMask,
                    )?;
                    let processed_image = image_values::straight_coverage(
                        processed_image,
                        crate::EffectAlphaConsumer::AlphaMask,
                    )?;
                    let original_image = set_image_format(original_image, format)?;
                    let processed_format = processed_layout
                        .format()
                        .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                    let processed_image = set_image_format(processed_image, processed_format)?;
                    let image = map_frame(original_image, format, |mut frame| {
                        window.apply_region(
                            frame.allocation_mut(),
                            processed_image.image().expect("checked preview raster").0.pixels(),
                            [i64::from(origin[0]), i64::from(origin[1])],
                            width,
                            sampling,
                            &mut || scalar_checkpoint(control),
                        )?;
                        frame.view().validate_controlled(&mut || scalar_checkpoint(control))?;
                        Ok(frame)
                    })?;
                    buffers.release(processed_image);
                    image
                }
                EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
                    let boxes = placement.boxes().ok_or_else(|| {
                        unsupported_float_graph_node(node.id, "grain sample display was not bound")
                    })?;
                    let mut image = buffers.take(
                        &mut remaining_uses,
                        *input,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    if image_domain_transition_reads_pixels(compiled, Some(node.id), *input) {
                        image = buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                        image = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *input,
                            image,
                            control,
                        )?;
                    }
                    let image = buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                    if image.layout().raster().map(|(extent, _)| extent) != Some(boxes.extent()) {
                        return Err(unsupported_float_graph_node(
                            node.id,
                            "grain sample grid mismatch",
                        ));
                    }
                    let image = image_values::straight_coverage(
                        image,
                        crate::EffectAlphaConsumer::AlphaMask,
                    )?;
                    let format = image
                        .layout()
                        .format()
                        .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                    let image = set_image_format(image, format)?;
                    let origin =
                        image.layout().raster().map(|(_, origin)| origin).ok_or_else(|| {
                            unsupported_float_graph_node(node.id, "grain sample display is empty")
                        })?;
                    let image = map_frame(image, format, |mut frame| {
                        let width = frame.width() as usize;
                        boxes.apply_region(
                            frame.allocation_mut(),
                            [i64::from(origin[0]), i64::from(origin[1])],
                            width,
                            &mut || scalar_checkpoint(control),
                        )?;
                        frame.view().validate_controlled(&mut || scalar_checkpoint(control))?;
                        Ok(frame)
                    })?;
                    image
                }
                EffectGraphNodeKind::VideoCollage { input, sources, grade } => {
                    let mut primary = buffers.take(
                        &mut remaining_uses,
                        *input,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    if image_domain_transition_reads_pixels(compiled, Some(node.id), *input) {
                        primary =
                            buffers.tighten(primary, 0, scope, peak_working_bytes, control)?;
                        primary = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *input,
                            primary,
                            control,
                        )?;
                    }
                    let primary =
                        buffers.tighten(primary, 0, scope, peak_working_bytes, control)?;
                    let Some((frame, origin)) = primary.into_image() else {
                        return Err(unsupported_float_graph_node(
                            node.id,
                            "video_collage_requires_primary_raster",
                        ));
                    };
                    let mut rasters = Vec::with_capacity(sources.len());
                    for source in sources.iter() {
                        match source {
                            None => rasters.push(None),
                            Some(id) => {
                                let Some(EffectGraphNodeKind::ExternalInput { slot, .. }) =
                                    compiled.graph().node(*id).map(|node| &node.kind)
                                else {
                                    return Err(EffectFloatExecutionError::VideoCollage(
                                        crate::VideoCollageError::Sources,
                                    ));
                                };
                                let raster = auxiliary
                                    .iter()
                                    .find(|binding| binding.slot == *slot)
                                    .ok_or(EffectFloatExecutionError::AuxiliaryInput(
                                        EffectExecutionError::AuxiliaryFrameMissing { slot: *slot },
                                    ))?
                                    .raster;
                                let uses = remaining_uses.get_mut(id).ok_or(
                                    EffectFloatExecutionError::MissingOutput { node_id: *id },
                                )?;
                                *uses = uses.checked_sub(1).ok_or(
                                    EffectFloatExecutionError::MissingOutput { node_id: *id },
                                )?;
                                rasters.push(Some(raster));
                            }
                        }
                    }
                    let output_bytes = (frame.width() as usize)
                        .checked_mul(frame.height() as usize)
                        .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()))
                        .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                    buffers.admit(output_bytes, scope, peak_working_bytes, control)?;
                    let pixels = crate::video_collage::apply_video_collage_controlled(
                        frame.view(),
                        &rasters,
                        *grade,
                        &mut || scalar_checkpoint(control),
                    )?;
                    let format =
                        frame.format().with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                    let output = crate::EffectFloatFrame::from_validated_parts(
                        frame.extent(),
                        format,
                        frame.sampling(),
                        pixels,
                    );
                    output.view().validate_controlled(&mut || scalar_checkpoint(control))?;
                    crate::EffectFloatImage::from_frame(output, origin)?
                }
                EffectGraphNodeKind::AuxiliaryEffect {
                    input: input_id,
                    auxiliary: auxiliary_id,
                    op,
                    sampling: op_sampling,
                    output_matte,
                    ..
                } => 'auxiliary_effect: {
                    let mut primary = buffers.take(
                        &mut remaining_uses,
                        *input_id,
                        0,
                        scope,
                        peak_working_bytes,
                        control,
                    )?;
                    if image_domain_transition_reads_pixels(compiled, Some(node.id), *input_id) {
                        primary =
                            buffers.tighten(primary, 0, scope, peak_working_bytes, control)?;
                        primary = apply_image_domain_transition(
                            compiled,
                            Some(node.id),
                            *input_id,
                            primary,
                            control,
                        )?;
                    }
                    let primary =
                        buffers.tighten(primary, 0, scope, peak_working_bytes, control)?;
                    let primary_layout = primary.layout();
                    let special = matches!(
                        op,
                        EffectRenderOp::Glass { .. }
                            | EffectRenderOp::VectorBlur { .. }
                            | EffectRenderOp::CameraLensBlur { .. }
                            | EffectRenderOp::LightingEffects { .. }
                            | EffectRenderOp::Vegas { .. }
                    );
                    let primary = if special {
                        primary
                    } else {
                        let converted = image_values::straight_coverage(
                            primary,
                            crate::EffectAlphaConsumer::StraightCoverageOperation,
                        )?;
                        let format = converted
                            .layout()
                            .format()
                            .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
                        set_image_format(converted, format)?
                    };
                    let Some((mut frame, origin)) = primary.into_image() else {
                        // An empty primary has no pixels to edit; keep its actual
                        // representation instead of inventing an allocation.
                        let format =
                            if *output_matte && matches!(op, EffectRenderOp::SetMatte { .. }) {
                                primary_layout
                                    .format()
                                    .with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage)
                                    .with_domain(crate::EffectColorDomain::AlphaMask)
                            } else {
                                primary_layout.format()
                            };
                        break 'auxiliary_effect crate::EffectFloatImage::empty(
                            format,
                            primary_layout.sampling(),
                        )?;
                    };
                    let external = match compiled.graph().node(*auxiliary_id).map(|node| &node.kind)
                    {
                        Some(EffectGraphNodeKind::ExternalInput { slot, .. }) => Some(*slot),
                        _ => None,
                    };
                    let binding = match external {
                        Some(slot) => {
                            Some(auxiliary.iter().find(|binding| binding.slot == slot).ok_or(
                                EffectFloatExecutionError::AuxiliaryInput(
                                    EffectExecutionError::AuxiliaryFrameMissing { slot },
                                ),
                            )?)
                        }
                        None => None,
                    };
                    let mut owned_auxiliary: Option<crate::EffectFloatImage> = None;
                    let mut borrowed_auxiliary: Option<crate::EffectFloatFrameView<'_>> = None;
                    if external.is_some() && compiled.external_auxiliary_is_read_only(*auxiliary_id)
                    {
                        borrowed_auxiliary = Some(binding.expect("external binding").raster.frame);
                        let uses = remaining_uses.get_mut(auxiliary_id).ok_or(
                            EffectFloatExecutionError::MissingOutput { node_id: *auxiliary_id },
                        )?;
                        *uses = uses.checked_sub(1).ok_or(
                            EffectFloatExecutionError::MissingOutput { node_id: *auxiliary_id },
                        )?;
                    } else {
                        let value = buffers.take_value(
                            &mut remaining_uses,
                            *auxiliary_id,
                            0,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        let mut image = buffers.materialize(
                            value,
                            *auxiliary_id,
                            0,
                            scope,
                            peak_working_bytes,
                            control,
                        )?;
                        if image_domain_transition_reads_pixels(
                            compiled,
                            Some(node.id),
                            *auxiliary_id,
                        ) {
                            image =
                                buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                            image = apply_image_domain_transition(
                                compiled,
                                Some(node.id),
                                *auxiliary_id,
                                image,
                                control,
                            )?;
                        }
                        image = buffers.tighten(image, 0, scope, peak_working_bytes, control)?;
                        owned_auxiliary = Some(image);
                    }
                    let auxiliary_view = match &owned_auxiliary {
                        Some(image) => image.image().map(|(frame, _)| frame.view()),
                        None => borrowed_auxiliary,
                    };
                    let Some(auxiliary_view) = auxiliary_view else {
                        return Err(unsupported_float_graph_node(
                            node.id,
                            "auxiliary_effect_requires_raster",
                        ));
                    };
                    let raster = match binding {
                        Some(binding) => {
                            crate::AuxiliaryFloatFrame { frame: auxiliary_view, ..binding.raster }
                        }
                        None => crate::AuxiliaryFloatFrame::new(
                            auxiliary_view,
                            crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
                        ),
                    };
                    let source_extent = frame.extent();
                    let mut output_origin = origin;
                    let output = if *output_matte && let EffectRenderOp::SetMatte { grade } = op {
                        let width = source_extent.width();
                        let height = source_extent.height();
                        let produced =
                            crate::set_matte::apply_set_matte_auxiliary_region_controlled(
                                frame.allocation_mut(),
                                crate::adjustment::EffectRasterRegion::new(
                                    width, height, 0, 0, width, height,
                                ),
                                raster,
                                *grade,
                                *op_sampling,
                                true,
                                &mut || scalar_checkpoint(control),
                            )?;
                        if !produced {
                            return Err(unsupported_float_graph_node(node.id, "layer_matte"));
                        }
                        frame.set_format_after_write(
                            frame.format().with_domain(crate::EffectColorDomain::AlphaMask),
                        );
                        frame
                    } else if let EffectRenderOp::VectorBlur { grade } = op {
                        crate::vector_blur::execute_vector_blur_node(
                            frame,
                            extent,
                            Some((raster, *op_sampling)),
                            *grade,
                            control,
                        )?
                    } else if let EffectRenderOp::LightingEffects { grade } = op {
                        crate::lighting_effects::apply_lighting_effects_controlled(
                            frame,
                            extent,
                            Some((raster, *op_sampling)),
                            **grade,
                            control,
                        )?
                    } else if let EffectRenderOp::CameraLensBlur { grade } = op {
                        crate::camera_lens_blur::execute_lens_blur_node(
                            frame,
                            extent,
                            Some((raster, *op_sampling)),
                            **grade,
                            control,
                        )?
                    } else if let EffectRenderOp::Glass { grade, lighting, projection } = op {
                        crate::glass::execute_glass_node(
                            frame,
                            *grade,
                            lighting.as_deref(),
                            *projection,
                            extent,
                            Some((raster, *op_sampling)),
                            node.id,
                            control,
                        )?
                    } else if let EffectRenderOp::DisplacementMap { grade } = op
                        && grade.output_outset() != [0, 0]
                    {
                        let bounds = crate::EffectRasterBounds::from_extent(source_extent)
                            .checked_outset(grade.output_outset())
                            .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                        let out_extent = bounds.extent();
                        let len = (out_extent.width() as usize)
                            .checked_mul(out_extent.height() as usize)
                            .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                        let bytes = len
                            .checked_mul(std::mem::size_of::<[f32; 4]>())
                            .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
                        buffers.admit(bytes, scope, peak_working_bytes, control)?;
                        let mut displaced = Vec::new();
                        displaced.try_reserve_exact(len).map_err(|_| {
                            crate::EffectFloatFrameError::AllocationUnavailable {
                                required_bytes: bytes,
                            }
                        })?;
                        while displaced.len() < len {
                            scalar_checkpoint(control)?;
                            displaced
                                .resize(len.min(displaced.len().saturating_add(4096)), [0.0; 4]);
                        }
                        crate::straight_alpha::premultiply_rgba_controlled(
                            frame.pixels_mut(),
                            &mut || scalar_checkpoint(control),
                        )?;
                        crate::displacement_map::render_displacement(
                            &mut displaced,
                            frame.pixels(),
                            source_extent,
                            bounds,
                            raster,
                            *op_sampling,
                            *grade,
                            &mut || scalar_checkpoint(control),
                        )?;
                        output_origin = [
                            origin[0]
                                .checked_add(bounds.origin()[0])
                                .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?,
                            origin[1]
                                .checked_add(bounds.origin()[1])
                                .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?,
                        ];
                        crate::EffectFloatFrame::from_validated_parts(
                            out_extent,
                            frame.format(),
                            frame.sampling(),
                            displaced,
                        )
                    } else if let EffectRenderOp::Vegas { grade, .. } = op {
                        crate::vegas::execute_vegas_auxiliary_controlled(
                            frame.allocation_mut(),
                            source_extent.width() as usize,
                            source_extent.height() as usize,
                            raster,
                            *op_sampling,
                            grade,
                            &mut || scalar_checkpoint(control),
                        )
                        .map_err(|error| match error {
                            crate::vegas::VegasControlledError::Vegas(error) => {
                                EffectFloatExecutionError::Vegas(error)
                            }
                            crate::vegas::VegasControlledError::Checkpoint(error) => error,
                        })?;
                        frame
                    } else {
                        let supported = crate::auxiliary::apply_auxiliary_effect_f32(
                            frame.allocation_mut(),
                            source_extent.width(),
                            source_extent.height(),
                            op,
                            raster,
                            *op_sampling,
                            &mut || scalar_checkpoint(control),
                        )?;
                        if !supported {
                            return Err(unsupported_float_graph_node(
                                node.id,
                                "auxiliary_kernel_unavailable",
                            ));
                        }
                        frame
                    };
                    output.view().validate_controlled(&mut || scalar_checkpoint(control))?;
                    if let Some(image) = owned_auxiliary {
                        buffers.release(image);
                    }
                    crate::EffectFloatImage::from_frame(output, output_origin)?
                }
                EffectGraphNodeKind::ExternalInput { .. } => {
                    unreachable!("external input is materialized before the node match")
                }
            })
        };
        buffers.admit(output.retained_bytes(), scope, peak_working_bytes, control)?;
        buffers.outputs.insert(node.id, output);
    }
    let Some(output_id) = compiled.graph().output else {
        let input = input
            .ok_or_else(|| unsupported_float_graph_node(EffectGraphNodeId(0), "missing_output"))?;
        return if mode == ScalarImageMode::Layout {
            scalar_checkpoint(control)?;
            Ok(FloatProcessorImageResult::Layout(input.layout()?))
        } else {
            buffers.duplicate(input, 0, scope, peak_working_bytes, control).map(|image| {
                FloatProcessorImageResult::Output(crate::EffectFloatImageOutput::Complete(image))
            })
        };
    };
    let output = buffers
        .outputs
        .remove(&output_id)
        .ok_or(EffectFloatExecutionError::MissingOutput { node_id: output_id })?;
    if mode == ScalarImageMode::Layout {
        let layout = image_layout::transition(compiled, None, output_id, output.layout())?;
        scalar_checkpoint(control)?;
        return Ok(FloatProcessorImageResult::Layout(layout));
    }
    let output = buffers.materialize(output, output_id, 0, scope, peak_working_bytes, control)?;
    let output = if image_domain_transition_reads_pixels(compiled, None, output_id) {
        buffers.tighten(output, 0, scope, peak_working_bytes, control)?
    } else {
        output
    };
    let output = apply_image_domain_transition(compiled, None, output_id, output, control)?;
    if let Some((frame, _)) = output.image() {
        frame.view().validate_controlled(&mut || scalar_checkpoint(control))?;
    }
    scalar_checkpoint(control)?;
    Ok(FloatProcessorImageResult::Output(
        crate::EffectFloatImageOutput::Complete(output),
    ))
}

fn custom_image_output(op: &EffectRenderOp) -> bool {
    matches!(op, EffectRenderOp::Custom { processor: Some(binding), .. } if binding.supports_image_output())
}

fn image_domain_transition_reads_pixels(
    compiled: &CompiledEffectGraph,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
) -> bool {
    compiled
        .domain_plan()
        .transitions
        .iter()
        .any(|edge| edge.consumer == consumer && edge.input == input)
}

fn image_domain_transition_format(
    compiled: &CompiledEffectGraph,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
    format: crate::EffectValueFormat,
) -> Result<Option<crate::EffectValueFormat>, EffectFloatExecutionError> {
    let Some(transition) = compiled
        .domain_plan()
        .transitions
        .iter()
        .find(|transition| transition.consumer == consumer && transition.input == input)
        .copied()
    else {
        return Ok(None);
    };
    if format.domain() != transition.from {
        return Err(crate::EffectFloatFrameError::FormatMismatch {
            expected: format.with_domain(transition.from),
            actual: format,
        }
        .into());
    }
    let alpha = if format.alpha().is_coverage() {
        if format.alpha() == mondrian_core::ColorFrameAlpha::Opaque {
            mondrian_core::ColorFrameAlpha::Opaque
        } else {
            mondrian_core::ColorFrameAlpha::StraightCoverage
        }
    } else {
        mondrian_core::ColorFrameAlpha::StraightFloat
    };
    Ok(Some(format.with_alpha(alpha).with_domain(transition.to)))
}

fn apply_image_domain_transition(
    compiled: &CompiledEffectGraph,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
    image: crate::EffectFloatImage,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatImage, EffectFloatExecutionError> {
    let Some(format) =
        image_domain_transition_format(compiled, consumer, input, image.layout().format())?
    else {
        return Ok(image);
    };
    image_values::map_frame(image, format, |frame| {
        apply_effect_domain_transition(compiled, consumer, input, frame, control)
    })
}

/// Declare a written image's representation without moving or reallocating pixels.
fn set_image_format(
    image: crate::EffectFloatImage,
    format: crate::EffectValueFormat,
) -> Result<crate::EffectFloatImage, EffectFloatExecutionError> {
    image_values::map_frame(image, format, |mut frame| {
        frame.set_format_after_write(format);
        Ok(frame)
    })
}

impl EffectExecutionSession {
    /// Execute the original complete-image schedule from a borrowed finite
    /// viewport, without making an eager caller-side copy. Its physical origin
    /// is zero and its support is the full viewport. This does not constrain
    /// subsequent provider allocations. The original bank/Control own all work;
    /// dynamic images neither read nor publish the scalar-frame cache.
    pub fn execute_compiled_image_from_frame_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImage, EffectFloatExecutionError> {
        self.execute_compiled_image_coverage_from_frame_f32(
            input,
            compiled,
            frame_seed,
            crate::EffectProcessorInputRegion::FullFrame,
            control,
        )
        .map(crate::EffectFloatImageOutput::into_complete)
    }

    /// Execute a terminal pixel demand on the borrowed viewport's original plane.
    /// Intermediate nodes still receive the complete values they need.
    pub fn execute_compiled_image_coverage_from_frame_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        coverage: crate::EffectProcessorInputRegion,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageOutput, EffectFloatExecutionError> {
        let result = (|| {
            scalar_checkpoint(control)?;
            let held = input
                .pixels()
                .len()
                .checked_mul(std::mem::size_of::<[f32; 4]>())
                .ok_or(crate::EffectFloatFrameError::ExtentOverflow)?;
            let mut scope = self.processor_execution();
            let budget = scope.working_bytes;
            scope.working_bytes = budget.checked_sub(held).ok_or(
                EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: held,
                    budget_bytes: budget,
                },
            )?;
            execute_borrowed_scalar_image_from_frame_on_bank(
                &mut scope,
                input,
                None,
                input.extent(),
                compiled,
                frame_seed,
                coverage,
                &[],
                &mut 0,
                control,
            )
        })();
        finish_scalar_attempt(self, control, result)
    }

    /// Query the complete result of the original compiled scalar schedule.
    /// Input is real producer metadata, not an empty image or synthetic raster.
    /// Native query actions use this Session's original bank/Control and may
    /// request upstream pixels through the compiler-bound source service.
    /// No output pixels or scalar-frame cache entries are produced. The result
    /// is metadata, not a lease or a promise that later processing cannot fail.
    #[allow(clippy::too_many_arguments)]
    pub fn query_compiled_image_layout_f32(
        &mut self,
        input: Option<crate::EffectFloatImageLayout>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImageLayout, EffectFloatExecutionError> {
        let result = query_borrowed_scalar_image_layout_on_bank(
            &mut self.processor_execution(),
            input,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            &mut 0,
            control,
        );
        finish_scalar_attempt(self, control, result)
    }

    /// Execute the existing compiled scalar schedule with complete per-node
    /// images. `extent` is the nominal viewport, not an allocation constraint.
    /// A connected empty input is `Some(empty)`. Signed storage/support and actual
    /// sampling survive each node. The original bank/Control own all work.
    ///
    /// This entry has no scalar-frame cache identity; it neither reads nor
    /// publishes that cache. Source clocks/preparation remain caller-owned.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_compiled_image_f32(
        &mut self,
        input: Option<&crate::EffectFloatImage>,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatImage, EffectFloatExecutionError> {
        let result = (|| {
            scalar_checkpoint(control)?;
            let held = input.map_or(0, crate::EffectFloatImage::retained_bytes);
            let mut scope = self.processor_execution();
            let budget = scope.working_bytes;
            scope.working_bytes = budget.checked_sub(held).ok_or(
                EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: held,
                    budget_bytes: budget,
                },
            )?;
            execute_borrowed_scalar_image_on_bank(
                &mut scope,
                input.map(crate::EffectFloatImage::view),
                extent,
                format,
                sampling,
                compiled,
                frame_seed,
                crate::EffectProcessorInputRegion::FullFrame,
                &[],
                &mut 0,
                control,
            )
            .map(crate::EffectFloatImageOutput::into_complete)
        })();
        finish_scalar_attempt(self, control, result)
    }

    /// Execute a graph with no eager entering image into explicit output
    /// staging. Named sources still need their original borrowed input service.
    /// Reachable external Source values reject before invoking any provider.
    pub fn generate_compiled_rgba_f32(
        &mut self,
        extent: crate::EffectFrameExtent,
        format: crate::EffectValueFormat,
        sampling: mondrian_core::ImageSampling,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
        let result = apply_compiled_effect_graph_rgba_f32_inner(
            self,
            None,
            extent,
            format,
            sampling,
            compiled,
            frame_seed,
            None,
            None,
            &[],
            control,
        );
        finish_scalar_attempt(self, control, result)
    }

    /// Execute one current-frame compiled graph over scene-linear Float32
    /// pixels.
    pub fn apply_compiled_rgba_f32(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
        let result = apply_compiled_effect_graph_rgba_f32_inner(
            self,
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            None,
            None,
            &[],
            control,
        );
        finish_scalar_attempt(self, control, result)
    }

    /// Execute a Float32 graph with validated external auxiliary slot bindings.
    ///
    /// Slot contents, extents, transforms and policies participate in the
    /// output cache identity. Graph-local auxiliary branches need no bindings.
    pub fn apply_compiled_rgba_f32_with_auxiliary(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
        let result = apply_compiled_effect_graph_rgba_f32_inner(
            self,
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            None,
            None,
            auxiliary,
            control,
        );
        finish_scalar_attempt(self, control, result)
    }

    /// Execute one current-frame Float32 graph while resolving explicit RGB
    /// processing-domain transitions through the caller's color Adapter.
    pub fn apply_compiled_rgba_f32_with_domain_processor<F>(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        domain_cache_key: EffectDomainProcessorCacheKey,
        processor: F,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
    {
        self.apply_compiled_rgba_f32_with_auxiliary_and_domain_processor(
            input,
            compiled,
            frame_seed,
            &[],
            domain_cache_key,
            processor,
            control,
        )
    }

    /// Execute a host-bound auxiliary graph and resolve its RGB domain edges.
    /// Auxiliary rasters must already satisfy their compiled format/domain
    /// declarations; the processor never guesses a second source color space.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_rgba_f32_with_auxiliary_and_domain_processor<F>(
        &mut self,
        input: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        frame_seed: i64,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        domain_cache_key: EffectDomainProcessorCacheKey,
        mut processor: F,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
    {
        let result = apply_compiled_effect_graph_rgba_f32_inner(
            self,
            Some(input),
            input.extent(),
            input.format(),
            input.sampling(),
            compiled,
            frame_seed,
            Some(domain_cache_key),
            Some(&mut processor),
            auxiliary,
            control,
        );
        finish_scalar_attempt(self, control, result)
    }
}

fn apply_effect_domain_transition(
    compiled: &CompiledEffectGraph,
    consumer: Option<EffectGraphNodeId>,
    input: EffectGraphNodeId,
    mut frame: crate::EffectFloatFrame,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    let Some(transition) = compiled
        .domain_plan()
        .transitions
        .iter()
        .find(|transition| transition.consumer == consumer && transition.input == input)
        .copied()
    else {
        return Ok(frame);
    };
    let expected = frame.format().with_domain(transition.from);
    if frame.format() != expected {
        return Err(EffectFloatExecutionError::FrameContract(
            crate::EffectFloatFrameError::FormatMismatch { expected, actual: frame.format() },
        ));
    }
    // A nonlinear stock-OCIO processor consumes independent RGB. Every nonzero
    // alpha is used directly at Float32 execution precision; zero-alpha emission
    // refuses this materialization instead of transforming associated channels.
    // Division and reassociation do not promise bit-reversible pixel values.
    let straight = if frame.alpha().is_coverage() {
        if frame.alpha() == mondrian_core::ColorFrameAlpha::Opaque {
            mondrian_core::ColorFrameAlpha::Opaque
        } else {
            mondrian_core::ColorFrameAlpha::StraightCoverage
        }
    } else {
        mondrian_core::ColorFrameAlpha::StraightFloat
    };
    frame = frame.into_alpha(straight).map_err(EffectFloatExecutionError::FrameContract)?;
    let Some(result) = control.process_domain_transition(frame.pixels_mut(), transition) else {
        return Err(EffectFloatExecutionError::UnsupportedNode {
            node_id: consumer.unwrap_or(input),
            reason: EffectFloatUnsupportedReason::ColorDomainConversionRequired {
                transitions: compiled.domain_plan().transitions.len(),
            },
        });
    };
    result.map_err(|reason| EffectFloatExecutionError::UnsupportedNode {
        node_id: consumer.unwrap_or(input),
        reason: EffectFloatUnsupportedReason::ColorDomainTransitionFailed {
            from: transition.from,
            to: transition.to,
            reason,
        },
    })?;
    frame.set_format_after_write(frame.format().with_domain(transition.to));
    frame.validate().map_err(EffectFloatExecutionError::FrameContract)?;
    Ok(frame)
}

/// Execute a compiled adjustment graph and blend the result over a float base frame.
pub fn apply_compiled_effect_graph_pass_rgba_f32(
    base: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    opacity: f32,
    blend_policy: mondrian_core::EffectPassBlendPolicy,
    frame_seed: i64,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_pass_rgba_f32(
        base,
        compiled,
        opacity,
        blend_policy,
        frame_seed,
        &mut crate::EffectProcessorControl::uncancelled(),
    )
}

impl EffectExecutionSession {
    /// Execute and blend one current-frame Float32 adjustment graph.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba_f32(
        &mut self,
        base: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
        if let Err(error) = base.validate_controlled(&mut || scalar_checkpoint(control)) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        if let Err(error) = scalar_checkpoint(control) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        self.apply_compiled_pass_rgba_f32_owned(
            base.to_owned().map_err(EffectFloatExecutionError::FrameContract)?,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            control,
        )
    }

    /// Execute and blend one adjustment graph into an owned Float32 base.
    ///
    /// The caller transfers the base allocation across the Effect execution
    /// Seam. Non-trivial passes reuse it for the blended output instead of
    /// cloning a second full-frame base after graph execution.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba_f32_owned(
        &mut self,
        base: crate::EffectFloatFrame,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
        let result = execute_owned_float_pass(
            base,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            control,
            |input, control| self.apply_compiled_rgba_f32(input, compiled, frame_seed, control),
        );
        finish_scalar_attempt(self, control, result)
    }
}

/// One owned-base pass kernel shared by resident and invocation-borrowed graph
/// execution. The graph callback runs at most once and cannot retain the base.
/// Its caller owns graph resources/cache policy; this function only admits and
/// blends the pass while transferring the original base allocation.
pub(crate) fn execute_owned_float_pass(
    mut base: crate::EffectFloatFrame,
    compiled: &CompiledEffectGraph,
    opacity: f32,
    blend_policy: crate::EffectPassBlendPolicy,
    frame_seed: i64,
    control: &mut crate::EffectProcessorControl<'_>,
    process: impl FnOnce(
        crate::EffectFloatFrameView<'_>,
        &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    base.view().validate_controlled(&mut || scalar_checkpoint(control))?;
    scalar_checkpoint(control)?;
    admit_single_frame_execution(
        compiled,
        EffectProcessingBackend::Cpu,
        EffectWorkingPrecision::Float32,
    )
    .map_err(EffectFloatExecutionError::ExecutionContract)?;
    if base.is_empty() {
        return Ok(base);
    }
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(EffectFloatExecutionError::FrameContract(
            crate::EffectFloatFrameError::InvalidOpacity,
        ));
    }
    if !has_positive_coverage(opacity)
        || (blend_policy == crate::EffectPassBlendPolicy::Mix && compiled.graph().is_identity())
    {
        return Ok(base);
    }
    let input = base.view();
    let processed = if compiled.requires_processor_input_service() {
        control.with_pass_input(input, |control| process(input, control))
    } else {
        process(input, control)
    }?;
    match blend_policy {
        crate::EffectPassBlendPolicy::Mix => {
            crate::mix_float_frames_controlled(&mut base, processed.view(), opacity, &mut || {
                scalar_checkpoint(control)
            })
        }
        crate::EffectPassBlendPolicy::Blend(mode) => crate::blend_float_frames_controlled(
            &mut base,
            processed.view(),
            opacity,
            mode,
            frame_seed,
            &mut || scalar_checkpoint(control),
        ),
    }?;
    scalar_checkpoint(control)?;
    Ok(base)
}

/// Execute and blend a float adjustment graph with renderer-owned domain processors.
pub fn apply_compiled_effect_graph_pass_rgba_f32_with_domain_processor<F>(
    base: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    opacity: f32,
    blend_policy: mondrian_core::EffectPassBlendPolicy,
    frame_seed: i64,
    domain_cache_key: EffectDomainProcessorCacheKey,
    processor: F,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
where
    F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
{
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_pass_rgba_f32_with_domain_processor(
        base,
        compiled,
        opacity,
        blend_policy,
        frame_seed,
        domain_cache_key,
        processor,
        &mut crate::EffectProcessorControl::uncancelled(),
    )
}

impl EffectExecutionSession {
    /// Execute and blend one current-frame Float32 adjustment graph with
    /// renderer-owned color-domain conversion.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba_f32_with_domain_processor<F>(
        &mut self,
        base: crate::EffectFloatFrameView<'_>,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        domain_cache_key: EffectDomainProcessorCacheKey,
        processor: F,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
    {
        if let Err(error) = base.validate_controlled(&mut || scalar_checkpoint(control)) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        if let Err(error) = scalar_checkpoint(control) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        self.apply_compiled_pass_rgba_f32_owned_with_domain_processor(
            base.to_owned().map_err(EffectFloatExecutionError::FrameContract)?,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            domain_cache_key,
            processor,
            control,
        )
    }

    /// Execute and blend one adjustment graph into an owned Float32 base while
    /// resolving explicit RGB processing-domain transitions.
    ///
    /// This is the ownership-preserving counterpart to
    /// [`Self::apply_compiled_pass_rgba_f32_with_domain_processor`].
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba_f32_owned_with_domain_processor<F>(
        &mut self,
        base: crate::EffectFloatFrame,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        domain_cache_key: EffectDomainProcessorCacheKey,
        processor: F,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
    {
        self.apply_compiled_pass_rgba_f32_owned_with_auxiliary_and_domain_processor(
            base,
            compiled,
            opacity,
            blend_policy,
            frame_seed,
            &[],
            domain_cache_key,
            processor,
            control,
        )
    }

    /// Execute and blend a host-bound auxiliary graph without cloning its owned base.
    /// The same single-frame admission, opacity and coverage rules apply as the
    /// corresponding entry without auxiliary inputs.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba_f32_owned_with_auxiliary_and_domain_processor<F>(
        &mut self,
        mut base: crate::EffectFloatFrame,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        auxiliary: &[crate::AuxiliaryFloatInput<'_>],
        domain_cache_key: EffectDomainProcessorCacheKey,
        processor: F,
        control: &mut crate::EffectProcessorControl<'_>,
    ) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError>
    where
        F: FnMut(&mut [[f32; 4]], EffectDomainTransition) -> Result<(), String>,
    {
        if let Err(error) = base.view().validate_controlled(&mut || scalar_checkpoint(control)) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        if let Err(error) = scalar_checkpoint(control) {
            return finish_scalar_attempt(self, control, Err(error));
        }
        compiled
            .admit_single_frame_backend_with_resolved_auxiliary(
                EffectProcessingBackend::Cpu,
                EffectWorkingPrecision::Float32,
            )
            .map_err(EffectFloatExecutionError::ExecutionContract)?;
        if base.is_empty() {
            return Ok(base);
        }
        let policy = blend_policy;
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(EffectFloatExecutionError::FrameContract(
                crate::EffectFloatFrameError::InvalidOpacity,
            ));
        }
        if !has_positive_coverage(opacity)
            || (policy == crate::EffectPassBlendPolicy::Mix && compiled.graph().is_identity())
        {
            return Ok(base);
        }

        let base_extent = base.extent();
        let bounds = compiled.output_raster_bounds(base_extent)?;
        let processed = self.apply_compiled_rgba_f32_with_auxiliary_and_domain_processor(
            base.view(),
            compiled,
            frame_seed,
            auxiliary,
            domain_cache_key,
            processor,
            control,
        )?;
        let processed = project_adjustment_raster(processed, bounds, base_extent, control)?;
        let blend_result = match policy {
            crate::EffectPassBlendPolicy::Mix => crate::mix_float_frames_controlled(
                &mut base,
                processed.view(),
                opacity,
                &mut || scalar_checkpoint(control),
            ),
            crate::EffectPassBlendPolicy::Blend(mode) => crate::blend_float_frames_controlled(
                &mut base,
                processed.view(),
                opacity,
                mode,
                frame_seed,
                &mut || scalar_checkpoint(control),
            ),
        };

        let result = blend_result.and_then(|()| scalar_checkpoint(control)).map(|()| base);
        finish_scalar_attempt(self, control, result)
    }
}

fn project_adjustment_raster(
    mut frame: crate::EffectFloatFrame,
    bounds: crate::EffectRasterBounds,
    canvas: crate::EffectFrameExtent,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, EffectFloatExecutionError> {
    let extent = frame.extent();
    if extent != bounds.extent() {
        return Err(crate::EffectFloatFrameError::GridExtentMismatch {
            expected: bounds.extent(),
            actual: extent,
        }
        .into());
    }
    let [x, y] = bounds.origin_half_pixels().map(i64::unsigned_abs);
    if [x, y] == [0, 0] {
        return Ok(frame);
    }
    let half_x = !x.is_multiple_of(2);
    let half_y = !y.is_multiple_of(2);
    let subpixel = half_x || half_y;
    if subpixel {
        frame = crate::materialize_straight_coverage(
            frame,
            crate::EffectAlphaConsumer::StraightCoverageOperation,
        )?;
    }
    let (_, format, sampling, mut pixels) = frame.into_parts();
    let stride = extent.width() as usize;
    let (width, height) = (canvas.width() as usize, canvas.height() as usize);
    let (left, top) = ((x / 2) as usize, (y / 2) as usize);

    // The fixed accumulator is contained in the enlarged raster. Reads
    // always follow the current destination in row-major order.
    if subpixel {
        crate::straight_alpha::premultiply_rgba_controlled(&mut pixels, &mut || {
            scalar_checkpoint(control)
        })?;
        let average = |a: [f32; 4], b: [f32; 4]| {
            std::array::from_fn(|channel| a[channel] * 0.5 + b[channel] * 0.5)
        };
        for row in 0..height {
            scalar_checkpoint(control)?;
            for column in 0..width {
                let start = (row + top) * stride + column + left;
                let horizontal = |index| {
                    if half_x {
                        average(pixels[index], pixels[index + 1])
                    } else {
                        pixels[index]
                    }
                };
                let sampled = if half_y {
                    average(horizontal(start), horizontal(start + stride))
                } else {
                    horizontal(start)
                };
                pixels[row * width + column] =
                    crate::coverage::straight_rgba_from_premultiplied(sampled);
            }
        }
    } else {
        for row in 0..height {
            scalar_checkpoint(control)?;
            let start = (top + row) * stride + left;
            pixels.copy_within(start..start + width, row * width);
        }
    }
    pixels.truncate(width * height);
    Ok(crate::EffectFloatFrame::from_validated_parts(
        canvas, format, sampling, pixels,
    ))
}

/// Execute and blend a compiled graph, failing on unresolved domains.
pub fn apply_compiled_effect_graph_pass(
    base: &[u8],
    width: u32,
    height: u32,
    compiled: &CompiledEffectGraph,
    opacity: f32,
    blend_policy: mondrian_core::EffectPassBlendPolicy,
    frame_seed: i64,
    out: &mut Vec<u8>,
) -> std::result::Result<(), EffectExecutionError> {
    let mut session =
        EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(usize::MAX));
    session.apply_compiled_pass_rgba8(
        base,
        width,
        height,
        compiled,
        opacity,
        blend_policy,
        frame_seed,
        out,
    )
}

impl EffectExecutionSession {
    /// Execute and blend one current-frame encoded RGBA8 adjustment graph.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_compiled_pass_rgba8(
        &mut self,
        base: &[u8],
        width: u32,
        height: u32,
        compiled: &CompiledEffectGraph,
        opacity: f32,
        blend_policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        out: &mut Vec<u8>,
    ) -> std::result::Result<(), EffectExecutionError> {
        admit_single_frame_execution(
            compiled,
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::NormalizedU8,
        )?;
        let required_len = width as usize * height as usize * 4;
        if out.len() != required_len {
            out.resize(required_len, 0);
        }
        if required_len == 0 || base.len() != required_len {
            out.clear();
            return Ok(());
        }
        if !has_positive_coverage(opacity.clamp(0.0, 1.0))
            || (blend_policy == crate::EffectPassBlendPolicy::Mix && compiled.graph().is_identity())
        {
            out.copy_from_slice(base);
            return Ok(());
        }

        let processed = self.apply_compiled_rgba8(base, width, height, compiled, frame_seed)?;
        blend_adjustment_result(base, &processed, width, height, opacity, blend_policy, out);
        Ok(())
    }
}

fn get_cached_effect_output(
    session: &mut EffectExecutionSession,
    input_fingerprint: &EffectInputContentFingerprint,
    width: u32,
    height: u32,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
) -> Option<Vec<u8>> {
    let key = effect_output_cache_key(input_fingerprint, width, height, compiled, frame_seed)?;
    session.get_encoded_output(&key)
}

fn put_cached_effect_output(
    session: &mut EffectExecutionSession,
    input_fingerprint: &EffectInputContentFingerprint,
    width: u32,
    height: u32,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    output: &[u8],
) {
    let Some(key) = effect_output_cache_key(input_fingerprint, width, height, compiled, frame_seed)
    else {
        return;
    };
    session.put_encoded_output(key, output.to_vec());
}

fn effect_output_cache_key(
    input_fingerprint: &EffectInputContentFingerprint,
    width: u32,
    height: u32,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
) -> Option<EffectOutputCacheKey> {
    if !compiled.output_cache_enabled()
        || !compiled.output_cache_policy().permits_cross_call_reuse()
        || width == 0
        || height == 0
    {
        return None;
    }

    Some(EffectOutputCacheKey {
        graph_identity: compiled.identity().clone(),
        input_fingerprint: *input_fingerprint,
        width,
        height,
        frame_seed: compiled.output_cache_policy().requires_frame_seed().then_some(frame_seed),
    })
}

#[cfg(test)]
fn get_cached_effect_output_f32(
    session: &mut EffectExecutionSession,
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
) -> Option<crate::EffectFloatFrame> {
    get_cached_effect_output_f32_with_auxiliary(
        session,
        input,
        compiled,
        frame_seed,
        domain_cache_key,
        None,
    )
}

fn get_cached_effect_output_f32_with_auxiliary(
    session: &mut EffectExecutionSession,
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
    auxiliary_fingerprint: Option<EffectInputContentFingerprint>,
) -> Option<crate::EffectFloatFrame> {
    let key = effect_output_cache_key_f32_with_auxiliary(
        input,
        compiled,
        frame_seed,
        domain_cache_key,
        auxiliary_fingerprint,
    )?;
    session.get_float_output(&key)
}

fn put_cached_effect_output_f32(
    session: &mut EffectExecutionSession,
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
    auxiliary_fingerprint: Option<EffectInputContentFingerprint>,
    output: &crate::EffectFloatFrame,
) {
    let Some(key) = effect_output_cache_key_f32_with_auxiliary(
        input,
        compiled,
        frame_seed,
        domain_cache_key,
        auxiliary_fingerprint,
    ) else {
        return;
    };
    session.put_float_output(key, output.clone());
}

#[cfg(test)]
fn effect_output_cache_key_f32(
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
) -> Option<EffectFloatOutputCacheKey> {
    effect_output_cache_key_f32_with_auxiliary(input, compiled, frame_seed, domain_cache_key, None)
}

fn effect_output_cache_key_f32_with_auxiliary(
    input: crate::EffectFloatFrameView<'_>,
    compiled: &CompiledEffectGraph,
    frame_seed: i64,
    domain_cache_key: Option<EffectDomainProcessorCacheKey>,
    auxiliary_fingerprint: Option<EffectInputContentFingerprint>,
) -> Option<EffectFloatOutputCacheKey> {
    if !effect_output_cache_enabled_f32(compiled, domain_cache_key.is_some()) || input.is_empty() {
        return None;
    }
    let input_fingerprint = match auxiliary_fingerprint {
        Some(auxiliary) => {
            combine_input_fingerprints(frame_buffer_fingerprint_f32(input.pixels()), auxiliary)
        }
        None => frame_buffer_fingerprint_f32(input.pixels()),
    };
    Some(EffectFloatOutputCacheKey {
        graph_identity: compiled.identity().clone(),
        input_fingerprint,
        width: input.extent().width(),
        height: input.extent().height(),
        input_format: input.format(),
        sampling: input.sampling(),
        frame_seed: compiled.output_cache_policy().requires_frame_seed().then_some(frame_seed),
        domain_cache_key,
    })
}

fn effect_output_cache_enabled_f32(
    compiled: &CompiledEffectGraph,
    domain_processor_available: bool,
) -> bool {
    compiled.output_cache_enabled()
        && compiled.output_cache_policy().permits_cross_call_reuse()
        && validate_float_effect_graph(compiled, domain_processor_available).is_ok()
}

fn validate_float_effect_graph(
    compiled: &CompiledEffectGraph,
    domain_processor_available: bool,
) -> Result<(), EffectFloatExecutionError> {
    compiled
        .admit_single_frame_backend_with_resolved_auxiliary(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32,
        )
        .map_err(EffectFloatExecutionError::ExecutionContract)?;
    validate_float_effect_domain(compiled, domain_processor_available)?;
    validate_float_effect_graph_shape(compiled)
}

fn validate_float_effect_domain(
    compiled: &CompiledEffectGraph,
    domain_processor_available: bool,
) -> Result<(), EffectFloatExecutionError> {
    if let Some(blocker) = compiled.domain_plan().blockers.first() {
        return Err(EffectFloatExecutionError::UnsupportedNode {
            node_id: blocker.consumer.unwrap_or(blocker.input),
            reason: EffectFloatUnsupportedReason::ColorDomainBlocked {
                blockers: compiled.domain_plan().blockers.len(),
            },
        });
    }
    if !domain_processor_available
        && let Some(transition) = compiled.domain_plan().transitions.first()
    {
        return Err(EffectFloatExecutionError::UnsupportedNode {
            node_id: transition.consumer.unwrap_or(transition.input),
            reason: EffectFloatUnsupportedReason::ColorDomainConversionRequired {
                transitions: compiled.domain_plan().transitions.len(),
            },
        });
    }
    Ok(())
}

fn validate_float_effect_graph_shape(
    compiled: &CompiledEffectGraph,
) -> Result<(), EffectFloatExecutionError> {
    for node_id in &compiled.schedule().ordered_nodes {
        let Some(node) = compiled.graph().node(*node_id) else {
            return Err(unsupported_float_graph_node(*node_id, "missing"));
        };
        match &node.kind {
            EffectGraphNodeKind::Source => {}
            EffectGraphNodeKind::ExternalInput { .. } => {}
            EffectGraphNodeKind::AuxiliaryEffect { op, .. } => {
                if !crate::auxiliary::supports_auxiliary_f32(op) {
                    return Err(unsupported_float_graph_node(
                        node.id,
                        "auxiliary_kernel_unavailable",
                    ));
                }
            }
            EffectGraphNodeKind::CustomSource { op, .. }
            | EffectGraphNodeKind::UnaryEffect { op, .. }
            | EffectGraphNodeKind::DomainEffect { op, .. } => {
                if !effect_render_op_supports_rgba_f32(op) {
                    return Err(EffectFloatExecutionError::UnsupportedNode {
                        node_id: node.id,
                        reason: EffectFloatUnsupportedReason::UnsupportedRenderOp {
                            op: effect_render_op_name(op),
                        },
                    });
                }
            }
            EffectGraphNodeKind::Blend { .. }
            | EffectGraphNodeKind::Mask { .. }
            | EffectGraphNodeKind::MaskSource { .. }
            | EffectGraphNodeKind::MaskCombine { .. }
            | EffectGraphNodeKind::MatteMix { .. }
            | EffectGraphNodeKind::PreviewWindow { .. }
            | EffectGraphNodeKind::GrainSampleBoxes { .. }
            | EffectGraphNodeKind::VideoCollage { .. }
            | EffectGraphNodeKind::MultiInput { .. } => {}
        }
    }
    Ok(())
}

fn admit_single_frame_execution(
    compiled: &CompiledEffectGraph,
    backend: EffectProcessingBackend,
    precision: EffectWorkingPrecision,
) -> Result<(), EffectExecutionAdmissionError> {
    compiled.execution_envelope().admit_single_frame_backend(backend, precision)
}

fn effect_render_op_supports_rgba_f32(op: &EffectRenderOp) -> bool {
    match op {
        EffectRenderOp::Custom { processor, .. } => {
            processor.as_ref().is_some_and(|binding| binding.supports_float32())
        }
        EffectRenderOp::TemporalFrameBlend { .. }
        | EffectRenderOp::TemporalFrameResample { .. }
        | EffectRenderOp::TemporalGrain { .. }
        | EffectRenderOp::Deflicker { .. }
        | EffectRenderOp::DisplacementMap { .. }
        | EffectRenderOp::VideoCollage { .. } => false,
        _ => true,
    }
}

fn unsupported_float_graph_node(
    node_id: EffectGraphNodeId,
    kind: &'static str,
) -> EffectFloatExecutionError {
    EffectFloatExecutionError::UnsupportedNode {
        node_id,
        reason: EffectFloatUnsupportedReason::UnsupportedGraphNode { kind },
    }
}

pub(crate) fn effect_render_op_name(op: &EffectRenderOp) -> &'static str {
    match op {
        EffectRenderOp::ColorAdjust { .. } => "color_adjust",
        EffectRenderOp::ExposureGrade { .. } => "exposure_grade",
        EffectRenderOp::WhiteBalance { .. } => "white_balance",
        EffectRenderOp::WhiteBalanceWorkbook { .. } => "white_balance_workbook",
        EffectRenderOp::Primaries { .. } => "primaries",
        EffectRenderOp::HdrGrading { .. } => "hdr_grading",
        EffectRenderOp::AscCdl { .. } => "asc_cdl",
        EffectRenderOp::GamutCompression { .. } => "gamut_compression",
        EffectRenderOp::GamutLimiter { .. } => "gamut_limiter",
        EffectRenderOp::HighlightRecovery { .. } => "highlight_recovery",
        EffectRenderOp::ColorCurves { .. } => "color_curves",
        EffectRenderOp::HueSaturationLightness { .. } => "hue_saturation_lightness",
        EffectRenderOp::ChromaKey { .. } => "chroma_key",
        EffectRenderOp::ChromaKeyWorkbook { .. } => "chroma_key_workbook",
        EffectRenderOp::LumaKeyMatte { .. } => "luma_key_matte",
        EffectRenderOp::Qualifier { .. } => "qualifier",
        EffectRenderOp::QualifierKeyer { .. } => "qualifier_keyer",
        EffectRenderOp::ThreeWayColor { .. } => "three_way_color",
        EffectRenderOp::MattePreview { .. } => "matte_preview",
        EffectRenderOp::GaussianBlur { .. } => "gaussian_blur",
        EffectRenderOp::GaussianBlurControlled { .. } => "gaussian_blur_controlled",
        EffectRenderOp::Sharpen { .. } => "sharpen",
        EffectRenderOp::Vignette { .. } => "vignette",
        EffectRenderOp::VignetteControlled { .. } => "vignette_controlled",
        EffectRenderOp::ChromaticAberration { .. } => "chromatic_aberration",
        EffectRenderOp::PrismBlur { .. } => "prism_blur",
        EffectRenderOp::Grain { .. } => "grain",
        EffectRenderOp::FilmGrain { .. } => "film_grain",
        EffectRenderOp::ShadowHighlight { .. } => "shadow_highlight",
        EffectRenderOp::ShadowHighlightTemporal { .. } => "shadow_highlight_temporal",
        EffectRenderOp::ColorCompressor { .. } => "color_compressor",
        EffectRenderOp::GamutMapping { .. } => "gamut_mapping",
        EffectRenderOp::LumetriColor { .. } => "lumetri_color",
        EffectRenderOp::Invert { .. } => "invert",
        EffectRenderOp::BoxBlur { .. } => "box_blur",
        EffectRenderOp::HueSaturation { .. } => "hue_saturation",
        EffectRenderOp::BlackAndWhite { .. } => "black_and_white",
        EffectRenderOp::ShiftChannels { .. } => "shift_channels",
        EffectRenderOp::DirectionalBlur { .. } => "directional_blur",
        EffectRenderOp::ChannelMixer { .. } => "channel_mixer",
        EffectRenderOp::FindEdges { .. } => "find_edges",
        EffectRenderOp::Threshold { .. } => "threshold",
        EffectRenderOp::Mosaic { .. } => "mosaic",
        EffectRenderOp::Posterize { .. } => "posterize",
        EffectRenderOp::Tint { .. } => "tint",
        EffectRenderOp::Vibrance { .. } => "vibrance",
        EffectRenderOp::Tritone { .. } => "tritone",
        EffectRenderOp::RadialBlur { .. } => "radial_blur",
        EffectRenderOp::Mirror { .. } => "mirror",
        EffectRenderOp::PolarCoordinates { .. } => "polar_coordinates",
        EffectRenderOp::Flip { .. } => "flip",
        EffectRenderOp::Ripple { .. } => "ripple",
        EffectRenderOp::WaveWarp { .. } => "wave_warp",
        EffectRenderOp::Transform { .. } => "transform",
        EffectRenderOp::StabilizationWarp { .. } => "stabilization_warp",
        EffectRenderOp::CornerPin { .. } => "corner_pin",
        EffectRenderOp::TurbulentDisplace { .. } => "turbulent_displace",
        EffectRenderOp::Deband { .. } => "deband",
        EffectRenderOp::Glow { .. } => "glow",
        EffectRenderOp::FractalNoise { .. } => "fractal_noise",
        EffectRenderOp::Keylight { .. } => "keylight",
        EffectRenderOp::MatteRefine { .. } => "matte_refine",
        EffectRenderOp::Ramp { .. } => "ramp",
        EffectRenderOp::Arithmetic { .. } => "arithmetic",
        EffectRenderOp::LeaveColor { .. } => "leave_color",
        EffectRenderOp::ChangeToColor { .. } => "change_to_color",
        EffectRenderOp::BroadcastSafe { .. } => "broadcast_safe",
        EffectRenderOp::HdrToneMapping { .. } => "hdr_tone_mapping",
        EffectRenderOp::TestSignals { .. } => "test_signals",
        EffectRenderOp::FourColorGradient { .. } => "four_color_gradient",
        EffectRenderOp::Checkerboard { .. } => "checkerboard",
        EffectRenderOp::CellPattern { .. } => "cell_pattern",
        EffectRenderOp::Fractal { .. } => "fractal",
        EffectRenderOp::RemoveColorMatting { .. } => "remove_color_matting",
        EffectRenderOp::PhotoFilter { .. } => "photo_filter",
        EffectRenderOp::Equalize { .. } => "equalize",
        EffectRenderOp::AutoCorrect { .. } => "auto_correct",
        EffectRenderOp::AutoCorrectTemporal { .. } => "auto_correct_temporal",
        EffectRenderOp::PaintBucket { .. } => "paint_bucket",
        EffectRenderOp::PixelPolly { .. } => "pixel_polly",
        EffectRenderOp::BallAction { .. } => "ball_action",
        EffectRenderOp::Plasma { .. } => "plasma",
        EffectRenderOp::Vegas { .. } => "vegas",
        EffectRenderOp::JpegDamage { .. } => "jpeg_damage",
        EffectRenderOp::Colorama { .. } => "colorama",
        EffectRenderOp::ChannelCombiner { .. } => "channel_combiner",
        EffectRenderOp::Grid { .. } => "grid",
        EffectRenderOp::CircleEllipse { .. } => "circle_ellipse",
        EffectRenderOp::CircleEllipseV2 { .. } => "circle_ellipse_v2",
        EffectRenderOp::Fill { .. } => "fill",
        EffectRenderOp::ColorBalance { .. } => "color_balance",
        EffectRenderOp::Choker { .. } => "choker",
        EffectRenderOp::Minimax { .. } => "minimax",
        EffectRenderOp::SpillSuppressor { .. } => "spill_suppressor",
        EffectRenderOp::ChannelBlur { .. } => "channel_blur",
        EffectRenderOp::Median { .. } => "median",
        EffectRenderOp::DustScratches { .. } => "dust_scratches",
        EffectRenderOp::KeyCleaner { .. } => "key_cleaner",
        EffectRenderOp::SmartBlur { .. } => "smart_blur",
        EffectRenderOp::BilateralBlur { .. } => "bilateral_blur",
        EffectRenderOp::ChromaticAberrationRemoval { .. } => "chromatic_aberration_removal",
        EffectRenderOp::Basic3D { .. } => "basic_3d",
        EffectRenderOp::CameraView { .. } => "camera_view",
        EffectRenderOp::BlankingFill { .. } => "blanking_fill",
        EffectRenderOp::Deinterlace { .. } => "deinterlace",
        EffectRenderOp::Watercolor { .. } => "watercolor",
        EffectRenderOp::Scanlines { .. } => "scanlines",
        EffectRenderOp::Abstraction { .. } => "abstraction",
        EffectRenderOp::Cartoon { .. } => "cartoon",
        EffectRenderOp::LightLeak { .. } => "light_leak",
        EffectRenderOp::ColorDifferenceKey { .. } => "color_difference_key",
        EffectRenderOp::CineonConverter { .. } => "cineon_converter",
        EffectRenderOp::ChromaticAdaptation { .. } => "chromatic_adaptation",
        EffectRenderOp::StarBurst { .. } => "star_burst",
        EffectRenderOp::ColorSpaceTransform { .. } => "color_space_transform",
        EffectRenderOp::OcioColorSpaceTransform { .. } => "ocio_color_space_transform",
        EffectRenderOp::AcesTransform { .. } => "aces_transform",
        EffectRenderOp::LightSweep { .. } => "light_sweep",
        EffectRenderOp::Shape { .. } => "shape",
        EffectRenderOp::SolidComposite { .. } => "solid_composite",
        EffectRenderOp::Beam { .. } => "beam",
        EffectRenderOp::Strobe { .. } => "strobe",
        EffectRenderOp::Highlight { .. } => "highlight",
        EffectRenderOp::RadialShadow { .. } => "radial_shadow",
        EffectRenderOp::FilmLook { .. } => "film_look",
        EffectRenderOp::ZoomBlur { .. } => "zoom_blur",
        EffectRenderOp::PageTurn { .. } => "page_turn",
        EffectRenderOp::SetMatte { .. } => "set_matte",
        EffectRenderOp::DisplacementMap { .. } => "displacement_map",
        EffectRenderOp::GrowBounds { .. } => "grow_bounds",
        EffectRenderOp::Smear { .. } => "smear",
        EffectRenderOp::Reshape { .. } => "reshape",
        EffectRenderOp::DetailPreservingUpscale { .. } => "detail_preserving_upscale",
        EffectRenderOp::Glass { .. } => "glass",
        EffectRenderOp::VectorBlur { .. } => "vector_blur",
        EffectRenderOp::LightRays { .. } => "light_rays",
        EffectRenderOp::CameraLensBlur { .. } => "camera_lens_blur",
        EffectRenderOp::AdvancedLightning { .. } => "advanced_lightning",
        EffectRenderOp::Paint { .. } => "paint",
        EffectRenderOp::Liquify { .. } => "liquify",
        EffectRenderOp::DeadPixelFixer { .. } => "dead_pixel_fixer",
        EffectRenderOp::FilmDamage { .. } => "film_damage",
        EffectRenderOp::LightingEffects { .. } => "lighting_effects",
        EffectRenderOp::VideoCollage { .. } => "video_collage",
        EffectRenderOp::LensDistortion { .. } => "lens_distortion",
        EffectRenderOp::LensFlare { .. } => "lens_flare",
        EffectRenderOp::Bulge { .. } => "bulge",
        EffectRenderOp::Split { .. } => "split",
        EffectRenderOp::LinearColorKey { .. } => "linear_color_key",
        EffectRenderOp::ColorOffset { .. } => "color_offset",
        EffectRenderOp::Extract { .. } => "extract",
        EffectRenderOp::BrightnessContrast { .. } => "brightness_contrast",
        EffectRenderOp::Levels { .. } => "levels",
        EffectRenderOp::Convolution { .. } => "convolution",
        EffectRenderOp::Offset { .. } => "offset",
        EffectRenderOp::Twirl { .. } => "twirl",
        EffectRenderOp::Spherize { .. } => "spherize",
        EffectRenderOp::Magnify { .. } => "magnify",
        EffectRenderOp::Dent { .. } => "dent",
        EffectRenderOp::Warp { .. } => "warp",
        EffectRenderOp::GridWarp { .. } => "grid_warp",
        EffectRenderOp::BezierWarp { .. } => "bezier_warp",
        EffectRenderOp::VrRotateSphere { .. } => "vr_rotate_sphere",
        EffectRenderOp::VrSphereToPlane { .. } => "vr_sphere_to_plane",
        EffectRenderOp::VrProject2D { .. } => "vr_project_2d",
        EffectRenderOp::WireRemoval { .. } => "wire_removal",
        EffectRenderOp::RoughenEdges { .. } => "roughen_edges",
        EffectRenderOp::EyedropperFill { .. } => "eyedropper_fill",
        EffectRenderOp::Noise { .. } => "noise",
        EffectRenderOp::MotionTile { .. } => "motion_tile",
        EffectRenderOp::Kaleidoscope { .. } => "kaleidoscope",
        EffectRenderOp::Bevel { .. } => "bevel",
        EffectRenderOp::Scatter { .. } => "scatter",
        EffectRenderOp::BrushStrokes { .. } => "brush_strokes",
        EffectRenderOp::ColorEmboss { .. } => "color_emboss",
        EffectRenderOp::Emboss { .. } => "emboss",
        EffectRenderOp::DropShadow { .. } => "drop_shadow",
        EffectRenderOp::UnsharpMask { .. } => "unsharp_mask",
        EffectRenderOp::Crop { .. } => "crop",
        EffectRenderOp::CropControlled { .. } => "crop_controlled",
        EffectRenderOp::SelectiveColor { .. } => "selective_color",
        EffectRenderOp::ParticleSystem { .. } => "particle_system",
        EffectRenderOp::MaskPathStroke { .. } => "mask_path_stroke",
        EffectRenderOp::Stroke { .. } => "stroke",
        EffectRenderOp::TemporalFrameBlend { .. } => "temporal_frame_blend",
        EffectRenderOp::TemporalFrameResample { .. } => "temporal_frame_resample",
        EffectRenderOp::TemporalGrain { .. } => "temporal_grain",
        EffectRenderOp::Deflicker { .. } => "deflicker",
        EffectRenderOp::SimpleWireRemoval { .. } => "simple_wire_removal",
        EffectRenderOp::SpatialGrain { .. } => "spatial_grain",
        EffectRenderOp::Lut3D { .. } => "lut3d",
        EffectRenderOp::ColorProfileConverter { .. } => "color_profile_converter",
        EffectRenderOp::DifferenceMatte { .. } => "difference_matte",
        EffectRenderOp::Blend { .. } => "blend",
        EffectRenderOp::CompoundArithmetic { .. } => "compound_arithmetic",
        EffectRenderOp::Calculations { .. } => "calculations",
        EffectRenderOp::SetChannels { .. } => "set_channels",
        EffectRenderOp::AnaglyphStereo { .. } => "anaglyph_stereo",
        EffectRenderOp::CleanPlate { .. } => "clean_plate",
        EffectRenderOp::CompoundBlur { .. } => "compound_blur",
        EffectRenderOp::Texturize { .. } => "texturize",
        EffectRenderOp::PictureInPicture { .. } => "picture_in_picture",
        EffectRenderOp::InnerOuterKey { .. } => "inner_outer_key",
        EffectRenderOp::Custom { .. } => "custom",
    }
}

fn frame_buffer_fingerprint(buffer: &[u8]) -> EffectInputContentFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-input.rgba8.v1");
    hasher.update((buffer.len() as u64).to_le_bytes());
    hasher.update(buffer);
    hasher.finalize().into()
}

/// Fingerprint the exact auxiliary raster a call bound to slot 0.
///
/// Extent, transform, delivery policy and pixels all participate: two calls that
/// differ in any of them must not share cached effect or node output.
fn auxiliary_frame_fingerprint(frame: &crate::AuxiliaryFrame<'_>) -> EffectInputContentFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-auxiliary.rgba8.v1");
    hasher.update((frame.extent.width() as u64).to_le_bytes());
    hasher.update((frame.extent.height() as u64).to_le_bytes());
    for component in frame.transform {
        hasher.update(component.to_bits().to_le_bytes());
    }
    hasher.update([frame.policy.resolution().identity_code()]);
    hasher.update((frame.pixels.len() as u64).to_le_bytes());
    hasher.update(frame.pixels);
    hasher.finalize().into()
}

fn combine_input_fingerprints(
    primary: EffectInputContentFingerprint,
    auxiliary: EffectInputContentFingerprint,
) -> EffectInputContentFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-input.rgba8-with-auxiliary.v1");
    hasher.update(primary);
    hasher.update(auxiliary);
    hasher.finalize().into()
}

fn validate_auxiliary_frame(
    frame: &crate::AuxiliaryFrame<'_>,
    slot: u32,
    width: u32,
    height: u32,
) -> Result<(), EffectExecutionError> {
    if !frame.is_valid() {
        return Err(EffectExecutionError::InvalidAuxiliaryFrame {
            slot,
            reason: "encoded_size_mismatch",
        });
    }
    if frame.policy.resolution() == crate::AuxiliaryResolution::MatchPrimary
        && !frame.matches_extent(width, height)
    {
        return Err(EffectExecutionError::InvalidAuxiliaryFrame {
            slot,
            reason: "resolution_mismatch",
        });
    }
    Ok(())
}

fn frame_buffer_fingerprint_f32(buffer: &[[f32; 4]]) -> EffectInputContentFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.effect-input.rgba-f32.v1");
    hasher.update((buffer.len() as u64).to_le_bytes());
    for pixel in buffer {
        for channel in pixel {
            hasher.update(channel.to_bits().to_le_bytes());
        }
    }
    hasher.finalize().into()
}

fn get_cached_node_output(
    session: &mut EffectExecutionSession,
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
    width: u32,
    height: u32,
    input_fingerprint: EffectInputContentFingerprint,
    frame_seed: i64,
) -> Option<Vec<u8>> {
    let key = effect_node_output_cache_key(
        compiled,
        node_id,
        width,
        height,
        input_fingerprint,
        frame_seed,
    )?;
    session.get_encoded_node(&key)
}

fn put_cached_node_output(
    session: &mut EffectExecutionSession,
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
    width: u32,
    height: u32,
    input_fingerprint: EffectInputContentFingerprint,
    frame_seed: i64,
    output: &[u8],
) {
    let Some(key) = effect_node_output_cache_key(
        compiled,
        node_id,
        width,
        height,
        input_fingerprint,
        frame_seed,
    ) else {
        return;
    };
    session.put_encoded_node(key, output.to_vec());
}

fn effect_node_output_cache_key(
    compiled: &CompiledEffectGraph,
    node_id: EffectGraphNodeId,
    width: u32,
    height: u32,
    input_fingerprint: EffectInputContentFingerprint,
    frame_seed: i64,
) -> Option<EffectNodeOutputCacheKey> {
    let profile = compiled.node_profiles().get(&node_id)?;
    if !profile.output_cache_enabled
        || !profile.cache_policy.permits_cross_call_reuse()
        || width == 0
        || height == 0
    {
        return None;
    }

    Some(EffectNodeOutputCacheKey {
        graph_identity: compiled.identity().clone(),
        node_id,
        input_fingerprint,
        width,
        height,
        frame_seed: profile.cache_policy.requires_frame_seed().then_some(frame_seed),
    })
}

fn release_consumed_node_inputs(
    node: &crate::EffectGraphNode,
    outputs: &mut HashMap<EffectGraphNodeId, Vec<u8>>,
    remaining_uses: &mut HashMap<EffectGraphNodeId, usize>,
    buffer_pool: &mut Vec<Vec<u8>>,
    required_len: usize,
) {
    for input in node.input_ids() {
        if let Some(buffer) =
            take_graph_input(outputs, remaining_uses, buffer_pool, input, required_len)
        {
            release_execution_buffer(buffer_pool, buffer);
        }
    }
}

fn take_graph_input(
    outputs: &mut HashMap<EffectGraphNodeId, Vec<u8>>,
    remaining_uses: &mut HashMap<EffectGraphNodeId, usize>,
    buffer_pool: &mut Vec<Vec<u8>>,
    node_id: EffectGraphNodeId,
    required_len: usize,
) -> Option<Vec<u8>> {
    let remaining = remaining_uses.get_mut(&node_id)?;
    if *remaining == 0 {
        return outputs.remove(&node_id);
    }
    if *remaining == 1 {
        *remaining = 0;
        return outputs.remove(&node_id);
    }

    *remaining -= 1;
    let source = outputs.get(&node_id)?;
    let mut cloned = take_execution_buffer(buffer_pool, required_len);
    cloned.copy_from_slice(source);
    Some(cloned)
}

fn take_execution_buffer(buffer_pool: &mut Vec<Vec<u8>>, required_len: usize) -> Vec<u8> {
    if let Some(mut buffer) = buffer_pool.pop() {
        if buffer.len() != required_len {
            buffer.resize(required_len, 0);
        }
        return buffer;
    }
    vec![0u8; required_len]
}

fn release_execution_buffer(buffer_pool: &mut Vec<Vec<u8>>, mut buffer: Vec<u8>) {
    buffer.clear();
    buffer_pool.push(buffer);
}

fn blend_graph_inputs_in_place(
    base: &mut [u8],
    overlay: &[u8],
    opacity: f32,
    blend_mode: BlendMode,
    frame_seed: i64,
) {
    for (i, (base_px, overlay_px)) in
        base.chunks_exact_mut(4).zip(overlay.chunks_exact(4)).enumerate()
    {
        let blended = blend_rgba_pixel_seeded(
            [base_px[0], base_px[1], base_px[2], base_px[3]],
            [overlay_px[0], overlay_px[1], overlay_px[2], overlay_px[3]],
            opacity,
            blend_mode,
            effect_graph_dither_seed(i as u32, frame_seed),
        );
        base_px.copy_from_slice(&blended);
    }
}

pub(crate) fn blend_rgba_f32_region_controlled<E>(
    base: &mut [[f32; 4]],
    overlay: &[[f32; 4]],
    region: EffectRasterRegion,
    opacity: f32,
    blend_mode: BlendMode,
    frame_seed: i64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if base.len() != overlay.len() || !region.is_valid_for(base.len()) {
        return Ok(false);
    }
    if base.is_empty() {
        checkpoint()?;
        return Ok(true);
    }
    let opacity = opacity.clamp(0.0, 1.0);
    if !has_positive_coverage(opacity) {
        checkpoint()?;
        return Ok(true);
    }

    let row_width = region.row_width();
    for (row_index, (base_row, overlay_row)) in
        base.chunks_mut(row_width).zip(overlay.chunks(row_width)).enumerate()
    {
        let row_start = region.global_row_start(row_index);
        for (chunk_index, (base_chunk, overlay_chunk)) in
            base_row.chunks_mut(4_096).zip(overlay_row.chunks(4_096)).enumerate()
        {
            checkpoint()?;
            let chunk_start = row_start + (chunk_index * 4_096) as u64;
            for (index, (base_px, overlay_px)) in
                base_chunk.iter_mut().zip(overlay_chunk.iter()).enumerate()
            {
                *base_px = blend_rgba_f32_pixel_seeded(
                    *base_px,
                    *overlay_px,
                    opacity,
                    blend_mode,
                    effect_graph_dither_seed((chunk_start + index as u64) as u32, frame_seed),
                );
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

pub(crate) fn effect_graph_dither_seed(pixel_index: u32, frame_seed: i64) -> u32 {
    pixel_index ^ (frame_seed as u32).rotate_left(13) ^ ((frame_seed >> 32) as u32).rotate_right(7)
}

fn apply_alpha_mask_in_place(
    input: &mut [u8],
    mask: &[u8],
    invert: bool,
    mask_op: crate::mask::MaskOp,
) {
    use crate::mask::MaskOp;
    for (out_px, mask_px) in input.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
        let mut matte = mask_px[3] as f32 / 255.0;
        if invert {
            matte = 1.0 - matte;
        }
        let src_alpha = out_px[3] as f32 / 255.0;
        let result = match mask_op {
            MaskOp::Add => src_alpha * matte,
            MaskOp::Subtract => src_alpha * (1.0 - matte),
            MaskOp::Intersect => src_alpha.min(matte),
            MaskOp::Difference => (src_alpha - matte).abs(),
        };
        out_px[3] = unit_to_u8(result);
    }
}

fn invert_alpha_mask_u8_in_place(mask: &mut [u8]) {
    for pixel in mask.chunks_exact_mut(4) {
        pixel[3] = u8::MAX.saturating_sub(pixel[3]);
    }
}

pub(crate) fn invert_alpha_mask_f32_in_place(mask: &mut [[f32; 4]]) {
    for pixel in mask {
        pixel[3] = 1.0 - pixel[3].clamp(0.0, 1.0);
    }
}

fn combine_alpha_masks_u8_in_place(left: &mut [u8], right: &[u8], mask_op: crate::MaskCombineMode) {
    for (left_pixel, right_pixel) in left.chunks_exact_mut(4).zip(right.chunks_exact(4)) {
        let a = left_pixel[3] as f32 / 255.0;
        let b = right_pixel[3] as f32 / 255.0;
        left_pixel[3] = unit_to_u8(combine_mask_coverage(a, b, mask_op));
    }
}

fn matte_mix_u8_in_place(base: &mut [u8], graded: &[u8], matte: &[u8], amount: f32) {
    for ((base_pixel, graded_pixel), matte_pixel) in
        base.chunks_exact_mut(4).zip(graded.chunks_exact(4)).zip(matte.chunks_exact(4))
    {
        let weight = (matte_pixel[3] as f32 / 255.0) * amount;
        for channel in 0..3 {
            base_pixel[channel] = unit_to_u8(
                (base_pixel[channel] as f32 / 255.0) * (1.0 - weight)
                    + (graded_pixel[channel] as f32 / 255.0) * weight,
            );
        }
    }
}

fn combine_mask_coverage(a: f32, b: f32, mask_op: crate::MaskCombineMode) -> f32 {
    use crate::{mask::MaskOp, MaskCombineMode};
    let a = a.clamp(0.0, 1.0);
    let b = b.clamp(0.0, 1.0);
    match mask_op {
        MaskCombineMode::Coverage(MaskOp::Add) => a.max(b),
        MaskCombineMode::Coverage(MaskOp::Subtract) => a * (1.0 - b),
        MaskCombineMode::Coverage(MaskOp::Intersect) => a.min(b),
        MaskCombineMode::Coverage(MaskOp::Difference) => (a - b).abs(),
        MaskCombineMode::Screen => a + (1.0 - a) * b,
        MaskCombineMode::Multiply => a * b,
    }
}

pub(crate) fn combine_alpha_masks_f32_in_place(
    left: &mut [[f32; 4]],
    right: &[[f32; 4]],
    mask_op: crate::MaskCombineMode,
) {
    for (left_pixel, right_pixel) in left.iter_mut().zip(right) {
        left_pixel[3] = combine_mask_coverage(left_pixel[3], right_pixel[3], mask_op);
    }
}

pub(crate) fn combine_alpha_masks_f32_controlled<E>(
    left: &mut [[f32; 4]],
    right: &[[f32; 4]],
    mask_op: crate::MaskCombineMode,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for (left_chunk, right_chunk) in left.chunks_mut(4_096).zip(right.chunks(4_096)) {
        checkpoint()?;
        combine_alpha_masks_f32_in_place(left_chunk, right_chunk, mask_op);
    }
    checkpoint()?;
    Ok(())
}

pub(crate) fn matte_mix_f32_in_place(
    base: &mut [[f32; 4]],
    graded: &[[f32; 4]],
    matte: &[[f32; 4]],
    amount: f32,
) {
    for ((base_pixel, graded_pixel), matte_pixel) in base.iter_mut().zip(graded).zip(matte) {
        let weight = matte_pixel[3].clamp(0.0, 1.0) * amount;
        if weight == 0.0 {
            continue;
        }
        if weight == 1.0 {
            base_pixel[..3].copy_from_slice(&graded_pixel[..3]);
            continue;
        }
        for channel in 0..3 {
            base_pixel[channel] =
                base_pixel[channel] * (1.0 - weight) + graded_pixel[channel] * weight;
        }
        // Grade mattes are picture-color selectors, never coverage authority.
        // Retain the base alpha verbatim, including HDR/float edge values.
    }
}

pub(crate) fn matte_mix_f32_controlled<E>(
    base: &mut [[f32; 4]],
    graded: &[[f32; 4]],
    matte: &[[f32; 4]],
    amount: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for ((base_chunk, graded_chunk), matte_chunk) in
        base.chunks_mut(4_096).zip(graded.chunks(4_096)).zip(matte.chunks(4_096))
    {
        checkpoint()?;
        matte_mix_f32_in_place(base_chunk, graded_chunk, matte_chunk, amount);
    }
    checkpoint()?;
    Ok(())
}

pub(crate) fn apply_alpha_mask_f32_region_controlled<E>(
    input: &mut [[f32; 4]],
    mask: &[[f32; 4]],
    invert: bool,
    mask_op: crate::mask::MaskOp,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for (input_chunk, mask_chunk) in input.chunks_mut(4_096).zip(mask.chunks(4_096)) {
        checkpoint()?;
        for (output, matte) in input_chunk.iter_mut().zip(mask_chunk) {
            output[3] = apply_mask_coverage(output[3], matte[3], invert, mask_op);
        }
    }
    checkpoint()?;
    Ok(())
}

fn apply_mask_coverage(source: f32, matte: f32, invert: bool, op: crate::mask::MaskOp) -> f32 {
    let matte = if invert {
        1. - matte.clamp(0., 1.)
    } else {
        matte.clamp(0., 1.)
    };
    let source = source.clamp(0., 1.);
    match op {
        crate::mask::MaskOp::Add => source * matte,
        crate::mask::MaskOp::Subtract => source * (1. - matte),
        crate::mask::MaskOp::Intersect => source.min(matte),
        crate::mask::MaskOp::Difference => (source - matte).abs(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn projecting_a_half_pixel_raster_keeps_the_adjustment_on_its_canvas() {
        use crate::{
            EffectColorDomain, EffectFloatFrame, EffectFrameExtent, EffectProcessorControl,
            EffectRasterBounds, EffectRasterChange, EffectRasterScale, EffectValueFormat,
            EffectWorkingPrecision,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling};

        let canvas = EffectFrameExtent::new(2, 1);
        let bounds = EffectRasterBounds::from_extent(canvas)
            .checked_apply(EffectRasterChange::Upscale(
                EffectRasterScale::from_percent(125.0).unwrap(),
            ))
            .unwrap();
        let red = [2.0, 0.0, -1.0, 1.0];
        let hidden = [17.0, 19.0, 21.0, 0.0];
        let blue = [0.0, 0.0, 3.0, 1.0];
        let frame = EffectFloatFrame::from_pixels(
            bounds.extent(),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            vec![red, hidden, blue, red, hidden, blue],
        )
        .unwrap();
        let projected = super::project_adjustment_raster(
            frame,
            bounds,
            canvas,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(projected.extent(), canvas);
        assert_eq!(
            projected.pixels(),
            &[[2.0, 0.0, -1.0, 0.5], [0.0, 0.0, 3.0, 0.5]]
        );
    }

    #[test]
    fn scalar_owner_stop_blocks_empty_identity_and_cached_output() {
        use crate::{EffectProcessorControl, EffectProcessorStopReason};
        let graph = crate::compile_reference_effect_graph(&crate::EffectRenderPlan {
            ops: vec![crate::EffectRenderOp::ColorAdjust {
                exposure: 1.0,
                contrast: 1.0,
                saturation: 1.0,
                working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
            }],
        })
        .expect("graph");
        let mut session = crate::EffectExecutionSession::default();
        let input = [[0.25, 0.5, 1.5, 0.5]];
        session
            .apply_compiled_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &graph,
                0,
                &mut EffectProcessorControl::uncancelled(),
            )
            .expect("populate");
        let mut checkpoint = || Some(EffectProcessorStopReason::Canceled);
        assert_eq!(
            session.apply_compiled_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input
                ),
                &graph,
                0,
                &mut EffectProcessorControl::new(&mut checkpoint)
            ),
            Err(super::EffectFloatExecutionError::Stopped {
                reason: EffectProcessorStopReason::Canceled
            })
        );
        let identity = crate::compile_reference_effect_graph(&crate::EffectRenderPlan::default())
            .expect("identity");
        for (pixels, width, height) in [(&input[..], 1, 1), (&[][..], 0, 0)] {
            let mut checkpoint = || Some(EffectProcessorStopReason::DeadlineExpired);
            assert_eq!(
                session.apply_compiled_rgba_f32(
                    crate::EffectFloatFrameView::new(
                        crate::EffectFrameExtent::new(width, height),
                        crate::EffectValueFormat::new(
                            crate::EffectWorkingPrecision::Float32,
                            crate::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        pixels
                    ),
                    &identity,
                    0,
                    &mut EffectProcessorControl::new(&mut checkpoint)
                ),
                Err(super::EffectFloatExecutionError::Stopped {
                    reason: EffectProcessorStopReason::DeadlineExpired
                })
            );
        }
        assert_eq!(input, [[0.25, 0.5, 1.5, 0.5]]);
    }

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn region_blend_checks_cancellation_at_bounded_pixel_chunks() {
        let mut base = vec![[0.0, 0.0, 0.0, 1.0]; 8_193];
        let overlay = vec![[1.0, 1.0, 1.0, 1.0]; 8_193];
        let mut checkpoints = 0_u32;
        let result = blend_rgba_f32_region_controlled(
            &mut base,
            &overlay,
            EffectRasterRegion::full_frame(8_193, 1),
            0.5,
            BlendMode::Dissolve,
            17,
            &mut || {
                checkpoints = checkpoints.saturating_add(1);
                if checkpoints == 2 {
                    Err(())
                } else {
                    Ok(())
                }
            },
        );

        assert_eq!(result, Err(()));
        assert_eq!(checkpoints, 2);
    }

    fn assert_scalar_admission_stops_before_invalid_tail(entry: u8) {
        let extent = crate::EffectFrameExtent::new(65_537, 1);
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let mut input = crate::EffectFloatFrame::from_pixels(
            extent,
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[0.25, -2.0, 8.0, 0.5]; 65_537],
        )
        .expect("complete initial owner");
        input.pixels_mut()[65_536][0] = f32::NAN;
        let graph =
            compile_reference_effect_graph(&EffectRenderPlan::default()).expect("identity graph");
        let mut session = EffectExecutionSession::default();
        let mut calls = 0;
        let mut owner = || {
            calls += 1;
            (calls == 2).then_some(crate::EffectProcessorStopReason::DeadlineExpired)
        };
        let mut control = crate::EffectProcessorControl::new(&mut owner);
        let result = match entry {
            0 => session.apply_compiled_rgba_f32(input.view(), &graph, 0, &mut control),
            1 => session.apply_compiled_pass_rgba_f32(
                input.view(),
                &graph,
                1.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                &mut control,
            ),
            2 => session.apply_compiled_pass_rgba_f32_owned(
                input,
                &graph,
                1.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                &mut control,
            ),
            3 => session.apply_compiled_pass_rgba_f32_with_domain_processor(
                input.view(),
                &graph,
                1.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                domain_cache_key(0),
                |_, _| Ok(()),
                &mut control,
            ),
            4 => session.apply_compiled_pass_rgba_f32_owned_with_domain_processor(
                input,
                &graph,
                1.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                domain_cache_key(0),
                |_, _| Ok(()),
                &mut control,
            ),
            _ => unreachable!("owned test entry"),
        };
        let error =
            result.expect_err("owner stop prevents publication and examining the next block");
        assert_eq!(
            error,
            EffectFloatExecutionError::Stopped {
                reason: crate::EffectProcessorStopReason::DeadlineExpired,
            }
        );
        assert_eq!(
            calls, 2,
            "the second bounded block is the exact owner frontier"
        );
    }

    macro_rules! scalar_admission_control {
        ($name:ident, $entry:expr) => {
            #[test]
            fn $name() {
                assert_scalar_admission_stops_before_invalid_tail($entry);
            }
        };
    }
    scalar_admission_control!(scalar_admission_borrowed_graph_stops_before_invalid_tail, 0);
    scalar_admission_control!(scalar_admission_borrowed_pass_stops_before_invalid_tail, 1);
    scalar_admission_control!(scalar_admission_owned_pass_stops_before_invalid_tail, 2);
    scalar_admission_control!(
        scalar_admission_borrowed_domain_pass_stops_before_invalid_tail,
        3
    );
    scalar_admission_control!(
        scalar_admission_owned_domain_pass_stops_before_invalid_tail,
        4
    );

    fn color_adjust(exposure: f32, contrast: f32, saturation: f32) -> EffectRenderOp {
        EffectRenderOp::ColorAdjust {
            exposure,
            contrast,
            saturation,
            working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
        }
    }

    fn domain_cache_key(revision: u64) -> EffectDomainProcessorCacheKey {
        let mut fingerprint = [0; 32];
        fingerprint[..8].copy_from_slice(&revision.to_le_bytes());
        EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint(fingerprint)
    }

    #[test]
    fn effect_input_fingerprints_are_content_complete_and_type_separated() {
        assert_ne!(
            frame_buffer_fingerprint(&[0, 1, 2, 3]),
            frame_buffer_fingerprint(&[0, 1, 2, 4])
        );
        assert_ne!(
            frame_buffer_fingerprint_f32(&[[0.0, 0.0, 0.0, 1.0]]),
            frame_buffer_fingerprint_f32(&[[-0.0, 0.0, 0.0, 1.0]])
        );
        assert_ne!(
            frame_buffer_fingerprint(&[0; 16]),
            frame_buffer_fingerprint_f32(&[[0.0; 4]])
        );
    }

    fn custom_u8_contract(determinism: crate::EffectDeterminism) -> crate::EffectExecutionContract {
        crate::EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::CPU_U8,
            determinism,
            state_model: crate::EffectStateModel::Stateless,
            temporal_input: crate::EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            resource_lifetime: crate::EffectResourceLifetime::Frame,
            topology: crate::EffectGraphTopology::LinearChain,
        }
    }

    fn prepare_custom_u8_extension(
        key: &str,
        determinism: crate::EffectDeterminism,
        processor: CustomEffectRenderProcessor,
    ) -> Arc<CompiledEffectGraph> {
        let effect_type = mondrian_core::effect_data::EffectType::External(key.to_owned());
        let params_builder: crate::EffectRenderParamsBuilder =
            Arc::new(|_, _| Ok(Some(serde_json::json!({}))));
        crate::register_effect_definition(
            crate::EffectDefinition::new(
                effect_type.key(),
                key,
                Default::default(),
                crate::EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(custom_u8_contract(determinism))
            .with_custom_render_backend(
                params_builder,
                None,
                crate::EffectCachePolicy::Deterministic,
                processor,
            ),
        )
        .expect("register legal test extension");
        crate::PreparedEffectProgram::prepare(
            &[crate::EffectNode::new(effect_type)],
            &[],
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("prepare legal test extension")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("evaluate legal test extension")
    }

    #[test]
    fn definition_frame_seed_contract_constrains_deterministic_custom_cache_keys() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_processor = Arc::clone(&calls);
        let compiled = prepare_custom_u8_extension(
            "test.cache.definition-frame-seeded",
            crate::EffectDeterminism::FrameSeeded,
            Arc::new(move |pixels, _, _, _, frame_seed| {
                calls_for_processor.fetch_add(1, Ordering::SeqCst);
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel[0] = frame_seed as u8;
                }
                Ok(())
            }),
        );
        let input = [7, 11, 13, 255];

        let mut session = EffectExecutionSession::default();
        let first = session
            .apply_compiled_rgba8(&input, 1, 1, &compiled, 41)
            .expect("first seeded frame");
        let repeated = session
            .apply_compiled_rgba8(&input, 1, 1, &compiled, 41)
            .expect("cached seeded frame");
        let second = session
            .apply_compiled_rgba8(&input, 1, 1, &compiled, 42)
            .expect("second seeded frame");

        assert_eq!(
            compiled.execution_envelope().aggregate().determinism,
            crate::EffectDeterminism::FrameSeeded
        );
        assert_eq!(
            compiled.output_cache_policy(),
            crate::EffectCachePolicy::FrameDependent
        );
        assert!(compiled.output_cache_enabled());
        assert!(compiled
            .node_profiles()
            .values()
            .all(|profile| profile.cache_policy == crate::EffectCachePolicy::FrameDependent));
        assert_eq!(first, repeated);
        assert_ne!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn definition_nondeterministic_contract_disables_all_compiled_caches() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_processor = Arc::clone(&calls);
        let compiled = prepare_custom_u8_extension(
            "test.cache.definition-nondeterministic",
            crate::EffectDeterminism::Nondeterministic,
            Arc::new(move |pixels, _, _, _, _| {
                let invocation = calls_for_processor.fetch_add(1, Ordering::SeqCst) + 1;
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel[0] = invocation as u8;
                }
                Ok(())
            }),
        );
        let input = [7, 11, 13, 255];

        let first =
            apply_compiled_effect_graph(&input, 1, 1, &compiled, 41).expect("first invocation");
        let second =
            apply_compiled_effect_graph(&input, 1, 1, &compiled, 41).expect("second invocation");

        assert_eq!(
            compiled.execution_envelope().aggregate().determinism,
            crate::EffectDeterminism::Nondeterministic
        );
        assert_eq!(
            compiled.output_cache_policy(),
            crate::EffectCachePolicy::Uncacheable
        );
        assert!(!compiled.output_cache_enabled());
        assert!(compiled.node_profiles().values().all(|profile| {
            profile.cache_policy == crate::EffectCachePolicy::Uncacheable
                && !profile.output_cache_enabled
        }));
        assert_ne!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn compiled_cpu_executors_admit_contract_before_identity_fast_paths() {
        let effect_type = mondrian_core::effect_data::EffectType::External(
            "test.execution.identity-stateful".to_owned(),
        );
        crate::register_effect_definition(
            crate::EffectDefinition::new(
                effect_type.key(),
                "Stateful identity",
                Default::default(),
                crate::EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(crate::EffectExecutionContract {
                execution_modes: crate::EffectExecutionModes::CPU_U8
                    .union(crate::EffectExecutionModes::CPU_F32),
                determinism: crate::EffectDeterminism::Deterministic,
                state_model: crate::EffectStateModel::StatefulSequential,
                temporal_input: crate::EffectTemporalInputExtent::CURRENT_FRAME,
                roi_propagation: crate::EffectRoiPropagation::PixelLocal,
                resource_lifetime: crate::EffectResourceLifetime::ContinuitySession,
                topology: crate::EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
        )
        .expect("register stateful identity");
        assert!(!crate::effect_library_types().contains(&effect_type));
        let compiled = crate::PreparedEffectProgram::prepare(
            &[crate::EffectNode::new(effect_type)],
            &[],
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("prepare stateful identity")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("evaluate stateful identity");
        assert!(compiled.graph().is_identity());
        assert!(compiled_effect_graph_has_rgba_f32_execution_shape(
            &compiled
        ));
        assert!(compiled_effect_graph_has_resolvable_rgba_f32_domain(
            &compiled, true
        ));
        assert!(
            !compiled_effect_graph_supports_rgba_f32_with_domain_processor(&compiled),
            "shape/domain queries must not erase continuity admission"
        );

        let expected = EffectExecutionAdmissionError::ContinuitySessionRequired;
        assert_eq!(
            apply_compiled_effect_graph(&[0, 0, 0, 255], 1, 1, &compiled, 0),
            Err(EffectExecutionError::ExecutionContract(expected))
        );
        let mut encoded_out = Vec::new();
        assert_eq!(
            apply_compiled_effect_graph_pass(
                &[0, 0, 0, 255],
                1,
                1,
                &compiled,
                0.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                &mut encoded_out,
            ),
            Err(EffectExecutionError::ExecutionContract(expected))
        );
        assert_eq!(
            apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.0, 0.0, 0.0, 1.0]]
                ),
                &compiled,
                0
            ),
            Err(EffectFloatExecutionError::ExecutionContract(expected))
        );
        assert_eq!(
            apply_compiled_effect_graph_pass_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.0, 0.0, 0.0, 1.0]]
                ),
                &compiled,
                0.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0
            ),
            Err(EffectFloatExecutionError::ExecutionContract(expected))
        );
        assert_eq!(
            apply_compiled_effect_graph_pass_rgba_f32_with_domain_processor(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.0, 0.0, 0.0, 1.0]]
                ),
                &compiled,
                0.0,
                mondrian_core::EffectPassBlendPolicy::Mix,
                0,
                domain_cache_key(1),
                |_, _| Ok(())
            ),
            Err(EffectFloatExecutionError::ExecutionContract(expected))
        );
    }

    #[test]
    fn display_encoded_effect_cannot_execute_as_scene_linear_without_ocio_transitions() {
        let display_domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &EffectRenderPlan { ops: vec![color_adjust(0.25, 1.0, 1.0)] },
            crate::EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid display-domain graph");

        assert!(compiled_effect_graph_has_rgba_f32_execution_shape(
            &compiled
        ));
        assert!(!compiled_effect_graph_has_resolvable_rgba_f32_domain(
            &compiled, false
        ));
        assert!(compiled_effect_graph_has_resolvable_rgba_f32_domain(
            &compiled, true
        ));
        assert!(!compiled_effect_graph_supports_rgba_f32(&compiled));
        assert_eq!(
            apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.18, 0.18, 0.18, 1.0]]
                ),
                &compiled,
                0
            ),
            Err(EffectFloatExecutionError::UnsupportedNode {
                node_id: EffectGraphNodeId(1),
                reason: EffectFloatUnsupportedReason::ColorDomainConversionRequired {
                    transitions: 2,
                },
            })
        );
        assert_eq!(
            apply_compiled_effect_graph(&[46, 46, 46, 255], 1, 1, &compiled, 0),
            Err(EffectExecutionError::ColorDomainConversionRequired { transitions: 2 })
        );
    }

    #[test]
    fn domain_processor_executes_in_place_round_trip_around_effect() {
        let display_domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &EffectRenderPlan { ops: vec![color_adjust(0.0, 1.0, 1.0)] },
            crate::EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid display-domain graph");
        let mut transitions = Vec::new();
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();

        let output = apply_compiled_effect_graph_rgba_f32_with_domain_processor(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                sampling,
                &[[0.4, 0.2, 0.1, 0.75]],
            ),
            &compiled,
            0,
            domain_cache_key(7),
            |pixels, transition| {
                transitions.push(transition);
                let scale = if transition.to == display_domain {
                    0.5
                } else {
                    2.0
                };
                for pixel in pixels {
                    for channel in &mut pixel[..3] {
                        *channel *= scale;
                    }
                }
                Ok(())
            },
        )
        .expect("execute graph with resolved domains");

        assert_eq!(output.sampling(), sampling);
        assert_eq!(transitions, compiled.domain_plan().transitions);
        for (actual, expected) in output[0].iter().zip([0.4, 0.2, 0.1, 0.75]) {
            assert!((actual - expected).abs() < 1.0e-6);
        }
    }

    #[test]
    fn domain_processor_failure_preserves_exact_transition_context() {
        let display_domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &EffectRenderPlan { ops: vec![color_adjust(0.0, 1.0, 1.0)] },
            crate::EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid display-domain graph");

        let error = apply_compiled_effect_graph_rgba_f32_with_domain_processor(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[0.4, 0.2, 0.1, 0.75]],
            ),
            &compiled,
            0,
            domain_cache_key(9_001),
            |_, transition| Err(format!("missing processor for {:?}", transition.to)),
        )
        .expect_err("processor failure must remain structured");

        assert!(matches!(
            error,
            EffectFloatExecutionError::UnsupportedNode {
                reason: EffectFloatUnsupportedReason::ColorDomainTransitionFailed {
                    from: crate::EffectColorDomain::SceneLinearRgb,
                    to,
                    reason,
                },
                ..
            } if to == display_domain && reason.contains("missing processor")
        ));
    }

    #[test]
    fn domain_processed_output_cache_isolated_by_renderer_color_context() {
        let display_domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &EffectRenderPlan {
                ops: vec![
                    color_adjust(0.0, 1.0, 1.0),
                    EffectRenderOp::Vignette { intensity: 0.1, feather: 0.8 },
                    color_adjust(0.0, 1.1, 0.9),
                    EffectRenderOp::Vignette { intensity: 0.05, feather: 0.6 },
                ],
            },
            crate::EffectColorDomainContract::preserving(display_domain),
        )
        .expect("valid cacheable display-domain graph");
        assert!(compiled.output_cache_enabled());
        let input = [[0.314_159, 0.271_828, 0.161_803, 0.875]];
        let mut processor_calls = 0;
        let mut session = EffectExecutionSession::default();

        for cache_key in [91_001, 91_001, 91_002] {
            session
                .apply_compiled_rgba_f32_with_domain_processor(
                    crate::EffectFloatFrameView::new(
                        crate::EffectFrameExtent::new(1, 1),
                        crate::EffectValueFormat::new(
                            crate::EffectWorkingPrecision::Float32,
                            crate::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &input,
                    ),
                    &compiled,
                    0,
                    domain_cache_key(cache_key),
                    |_, _| {
                        processor_calls += 1;
                        Ok(())
                    },
                    &mut crate::EffectProcessorControl::uncancelled(),
                )
                .expect("execute cacheable domain graph");
        }

        assert_eq!(
            processor_calls, 4,
            "same context hits; different context misses"
        );
    }

    #[test]
    fn inherited_domain_converter_without_key_never_reuses_or_publishes_scalar_output() {
        let display = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::ColorSpace::Rec709,
        };
        let compiled = crate::compile_reference_effect_graph_in_domain(
            &EffectRenderPlan {
                // Multiple CPU regions make this a real output-cache candidate;
                // a single cheap unary operation deliberately skips that cache.
                ops: vec![
                    color_adjust(0.5, 1.0, 1.0),
                    EffectRenderOp::Vignette { intensity: 0.1, feather: 0.8 },
                    color_adjust(0.0, 1.1, 0.9),
                    EffectRenderOp::Vignette { intensity: 0.05, feather: 0.6 },
                ],
            },
            crate::EffectColorDomainContract::preserving(display),
        )
        .unwrap();
        assert!(compiled.output_cache_enabled());
        assert!(compiled.domain_plan().requires_conversion());
        let pixels = [[0.25, 0.5, 1.25, 1.0]];
        let input = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let mut session = EffectExecutionSession::default();
        let mut control = crate::EffectProcessorControl::uncancelled();
        let keyed = session
            .apply_compiled_rgba_f32_with_domain_processor(
                input,
                &compiled,
                0,
                domain_cache_key(37),
                |_, _| Ok(()),
                &mut control,
            )
            .unwrap();
        let entries = session.diagnostics().cache_entries;
        assert!(
            entries > 0,
            "the explicit-key control must exercise caching"
        );
        let mut previous = keyed.pixels()[0][0];
        for offset in [0.25, 0.5] {
            let mut calls = 0;
            let mut convert = |pixels: &mut [[f32; 4]], _| {
                calls += 1;
                for pixel in pixels {
                    pixel[0] += offset;
                }
                Ok(())
            };
            let output = control
                .with_borrowed_domain_processor(&mut convert, |borrowed| {
                    session.apply_compiled_rgba_f32(input, &compiled, 0, borrowed)
                })
                .unwrap();
            assert_eq!(calls, compiled.domain_plan().transitions.len());
            assert!(
                output.pixels()[0][0] > previous,
                "a changed converter must execute"
            );
            previous = output.pixels()[0][0];
            assert_eq!(session.diagnostics().cache_entries, entries);
        }
        assert!(matches!(
            session.apply_compiled_rgba_f32(input, &compiled, 0, &mut control),
            Err(EffectFloatExecutionError::UnsupportedNode {
                reason: EffectFloatUnsupportedReason::ColorDomainConversionRequired { .. },
                ..
            })
        ));
        let mut calls = 0;
        let cached = session
            .apply_compiled_rgba_f32_with_domain_processor(
                input,
                &compiled,
                0,
                domain_cache_key(37),
                |_, _| {
                    calls += 1;
                    Ok(())
                },
                &mut control,
            )
            .unwrap();
        assert_eq!(cached.pixels(), keyed.pixels());
        assert_eq!(
            calls, 0,
            "explicit complete keys retain normal cache semantics"
        );
    }

    #[test]
    fn float_effect_graph_runs_color_adjust_without_clamping_extended_values() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![color_adjust(1.0, 1.0, 1.0)],
        })
        .expect("compile color adjust graph");

        let output = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[1.25, 0.25, 0.125, 1.0]],
            ),
            &compiled,
            0,
        )
        .expect("float color adjust");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert!((output[0][0] - 2.5).abs() <= 1.0e-6);
        assert!((output[0][1] - 0.5).abs() <= 1.0e-6);
        assert!((output[0][2] - 0.25).abs() <= 1.0e-6);
        assert_eq!(output[0][3], 1.0);
    }

    #[test]
    fn float_effect_graph_pass_blends_normal_adjustment_without_clamping_extended_values() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![color_adjust(1.0, 1.0, 1.0)],
        })
        .expect("compile color adjust graph");

        let output = apply_compiled_effect_graph_pass_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[1.25, 0.25, 0.125, 1.0]],
            ),
            &compiled,
            0.5,
            mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Normal),
            0,
        )
        .expect("float color adjust pass");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert!((output[0][0] - 1.875).abs() <= 1.0e-6);
        assert!((output[0][1] - 0.375).abs() <= 1.0e-6);
        assert!((output[0][2] - 0.1875).abs() <= 1.0e-6);
        assert_eq!(output[0][3], 1.0);
    }

    #[test]
    fn owned_float_effect_graph_pass_reuses_the_base_allocation() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![color_adjust(1.0, 1.0, 1.0)],
        })
        .expect("compile color adjust graph");
        let base = vec![[1.25, 0.25, 0.125, 1.0]; 64];
        let base_allocation = base.as_ptr();
        let mut session = EffectExecutionSession::default();

        let output = session
            .apply_compiled_pass_rgba_f32_owned(
                crate::EffectFloatFrame::from_pixels(
                    crate::EffectFrameExtent::new(8, 8),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    base,
                )
                .expect("complete owned Float input"),
                &compiled,
                0.5,
                mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Normal),
                0,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .expect("owned float color adjust pass");

        assert_eq!(output.as_ptr(), base_allocation);
        assert!((output[0][0] - 1.875).abs() <= 1.0e-6);
    }

    #[test]
    fn float_effect_graph_pass_supports_non_normal_blend_modes() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![color_adjust(0.0, 1.0, 1.0)],
        })
        .expect("compile color adjust graph");

        let output = apply_compiled_effect_graph_pass_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[0.25, 0.5, 0.75, 1.0]],
            ),
            &compiled,
            1.0,
            mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Multiply),
            0,
        )
        .expect("multiply stays on float pass path");

        assert!((output[0][0] - 0.0625).abs() <= 1.0e-6);
        assert!((output[0][1] - 0.25).abs() <= 1.0e-6);
        assert!((output[0][2] - 0.5625).abs() <= 1.0e-6);
        assert_eq!(output[0][3], 1.0);
    }

    #[test]
    fn float_effect_graph_caches_deterministic_multi_op_output() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                color_adjust(1.0, 1.0, 1.0),
                EffectRenderOp::Vignette { intensity: 0.1, feather: 0.8 },
                color_adjust(0.0, 1.1, 0.9),
                EffectRenderOp::Vignette { intensity: 0.05, feather: 0.6 },
            ],
        })
        .expect("compile float adjustment chain");
        let input = [[0.25, 0.5, 0.75, 1.0]];
        let mut session = EffectExecutionSession::default();

        let input_view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        );
        assert!(effect_output_cache_key_f32(input_view, &compiled, 7, None).is_some());
        assert!(
            get_cached_effect_output_f32(&mut session, input_view, &compiled, 7, None).is_none()
        );
        let output = session
            .apply_compiled_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &compiled,
                7,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .expect("float chain");

        assert_eq!(
            get_cached_effect_output_f32(&mut session, input_view, &compiled, 7, None),
            Some(output)
        );
    }

    #[test]
    fn float_output_cache_isolates_equal_pixels_with_different_sampling() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                color_adjust(1.0, 1.0, 1.0),
                EffectRenderOp::Vignette { intensity: 0.1, feather: 0.8 },
                color_adjust(0.0, 1.1, 0.9),
                EffectRenderOp::Vignette { intensity: 0.05, feather: 0.6 },
            ],
        })
        .unwrap();
        let extent = crate::EffectFrameExtent::new(1, 1);
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let pixels = [[0.25, 0.5, 0.75, 1.0]];
        let first = crate::EffectFloatFrameView::new(extent, format, sampling, &pixels);
        let second = crate::EffectFloatFrameView::new(
            extent,
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        assert_ne!(
            effect_output_cache_key_f32(first, &compiled, 7, None),
            effect_output_cache_key_f32(second, &compiled, 7, None)
        );
        let mut session = EffectExecutionSession::default();
        let original = session
            .apply_compiled_rgba_f32(
                first,
                &compiled,
                7,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(original.sampling(), sampling);
        assert!(get_cached_effect_output_f32(&mut session, second, &compiled, 7, None).is_none());
        let other = session
            .apply_compiled_rgba_f32(
                second,
                &compiled,
                7,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(other.sampling(), second.sampling());
        assert_eq!(
            get_cached_effect_output_f32(&mut session, first, &compiled, 7, None),
            Some(original)
        );
    }

    #[test]
    fn float_effect_graph_avoids_output_cache_for_low_cost_adjustments() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                color_adjust(1.0, 1.0, 1.0),
                EffectRenderOp::Vignette { intensity: 0.1, feather: 0.8 },
            ],
        })
        .expect("compile low-cost float adjustment chain");
        let input = [[0.25, 0.5, 0.75, 1.0]];
        let mut session = EffectExecutionSession::default();

        assert!(!compiled.output_cache_enabled());
        let input_view = crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &input,
        );
        assert!(effect_output_cache_key_f32(input_view, &compiled, 7, None).is_none());
        session
            .apply_compiled_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &compiled,
                7,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
            .expect("low-cost float chain");
        assert!(
            get_cached_effect_output_f32(&mut session, input_view, &compiled, 7, None).is_none()
        );
    }

    #[test]
    fn float_effect_graph_rejects_rgba8_only_custom_precision_at_admission() {
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |_buffer, _width, _height, _params, _frame_seed| Ok(()),
        ));
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![EffectRenderOp::Custom {
                key: "test.custom.rgba8-only".to_owned(),
                params: serde_json::json!({}),
                cache_key: None,
                cache_policy: crate::EffectCachePolicy::Deterministic,
                processor: Some(processor),
            }],
        })
        .expect("compile custom graph");

        let err = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[[0.25, 0.5, 0.75, 1.0]],
            ),
            &compiled,
            0,
        )
        .expect_err("custom effect without float ABI must fail closed");

        assert!(!compiled_effect_graph_supports_rgba_f32(&compiled));
        assert!(matches!(
            err,
            EffectFloatExecutionError::ExecutionContract(
                EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                    stage_index: 0,
                    backend: EffectProcessingBackend::Cpu,
                    precision: EffectWorkingPrecision::Float32,
                    admitted: crate::EffectExecutionModes::CPU_U8,
                }
            )
        ));
    }

    #[test]
    fn float_custom_processor_preserves_hdr_pixels_and_uses_float_admission() {
        let processor = crate::CustomEffectProcessorBinding::new_f32(Arc::new(
            |pixels, params, _frame_seed| {
                assert_eq!((pixels.width(), pixels.height()), (1, 1));
                pixels[0][0] += params["gain"].as_f64().unwrap_or_default() as f32;
                Ok(())
            },
        ));
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![EffectRenderOp::Custom {
                key: "test.custom.float32".to_owned(),
                params: serde_json::json!({ "gain": 0.75 }),
                cache_key: None,
                cache_policy: crate::EffectCachePolicy::Deterministic,
                processor: Some(processor),
            }],
        })
        .expect("compile float custom graph");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert_eq!(
            apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[2.0, -0.25, 0.5, 1.0]]
                ),
                &compiled,
                0
            )
            .expect("execute float custom graph")
            .pixels(),
            vec![[2.75, -0.25, 0.5, 1.0]]
        );
    }

    #[test]
    fn float_custom_processor_failure_keeps_original_pixels() {
        let processor = crate::CustomEffectProcessorBinding::new_f32(Arc::new(|pixels, _, _| {
            pixels[0][0] = 0.0;
            Err(mondrian_core::MondrianError::EffectGraphEvaluationFailed {
                reason: "processor failed".to_owned(),
            })
        }));
        let op = EffectRenderOp::Custom {
            key: "test.custom.failure".to_owned(),
            params: serde_json::json!({}),
            cache_key: None,
            cache_policy: crate::EffectCachePolicy::Uncacheable,
            processor: Some(processor),
        };
        let mut pixels = crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[2.0, -0.25, 0.5, 1.0]],
        )
        .expect("typed staging");
        assert!(matches!(
            apply_custom_render_op_f32(
                &mut pixels,
                &op,
                0,
                None,
                16,
                &mut crate::EffectProcessorControl::uncancelled()
            ),
            Err(EffectExecutionError::CustomProcessorFailed { .. })
        ));
        assert_eq!(pixels.pixels(), vec![[2.0, -0.25, 0.5, 1.0]]);
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
    }

    #[test]
    fn float_custom_processor_cannot_change_pixel_count() {
        let processor = crate::CustomEffectProcessorBinding::new_f32(Arc::new(|pixels, _, _| {
            *pixels = crate::EffectFloatFrame::from_pixels(
                crate::EffectFrameExtent::new(0, 0),
                pixels.format(),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                Vec::new(),
            )
            .expect("malformed owned extent");
            Ok(())
        }));
        let op = EffectRenderOp::Custom {
            key: "test.custom.resize".to_owned(),
            params: serde_json::json!({}),
            cache_key: None,
            cache_policy: crate::EffectCachePolicy::Uncacheable,
            processor: Some(processor),
        };
        let mut pixels = crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[2.0, -0.25, 0.5, 1.0]],
        )
        .expect("typed staging");
        assert!(matches!(
            apply_custom_render_op_f32(
                &mut pixels,
                &op,
                0,
                None,
                16,
                &mut crate::EffectProcessorControl::uncancelled()
            ),
            Err(EffectExecutionError::CustomProcessorFailed { .. })
        ));
        assert_eq!(pixels.pixels(), vec![[2.0, -0.25, 0.5, 1.0]]);
    }

    #[test]
    fn float_branching_blend_graph_preserves_hdr_and_straight_alpha() {
        let graph = EffectRenderGraph {
            nodes: vec![
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: color_adjust(1.0, 1.0, 1.0),
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Blend {
                        base: EffectGraphNodeId(0),
                        overlay: EffectGraphNodeId(1),
                        blend_mode: BlendMode::Normal,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };
        let compiled =
            crate::compile_reference_render_graph(graph).expect("compile branching float graph");
        let input = [[1.5, 0.25, -0.125, 0.5]];

        let output = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            7,
        )
        .expect("execute branching float graph");
        let expected = blend_rgba_f32_pixel_seeded(
            input[0],
            [3.0, 0.5, -0.25, 0.5],
            0.5,
            BlendMode::Normal,
            effect_graph_dither_seed(0, 7),
        );

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        for (actual, expected) in output[0].iter().zip(expected) {
            assert!((actual - expected).abs() <= 1.0e-6);
        }
        assert!(output[0][0] > 1.0);
        assert!(output[0][2] < 0.0);
        assert!((output[0][3] - 0.625).abs() <= f32::EPSILON);
    }

    #[test]
    fn float_mask_graph_uses_unquantized_matte_and_preserves_rgb() {
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let graph = EffectRenderGraph {
            nodes: vec![
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                            corner_radius: 0.0,
                        },
                        feather: 0.0,
                        expansion: 0.0,
                        opacity: 0.123_456,
                        invert: false,
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(0),
                        mask: EffectGraphNodeId(1),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };
        let compiled =
            crate::compile_reference_render_graph(graph).expect("compile float mask graph");
        let input = [[2.0, -0.25, 0.5, 0.8]];

        let output = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                sampling,
                &input,
            ),
            &compiled,
            0,
        )
        .expect("execute float mask graph");

        assert_eq!(output.sampling(), sampling);
        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert_eq!(&output[0][..3], &input[0][..3]);
        assert!((output[0][3] - 0.8 * 0.123_456).abs() <= 1.0e-6);
        assert!((output[0][3] * 255.0 - (output[0][3] * 255.0).round()).abs() > 1.0e-3);
    }

    fn grade_matte_graph(mask_op: crate::MaskCombineMode, amount: f32) -> Arc<CompiledEffectGraph> {
        let graph = EffectRenderGraph {
            nodes: vec![
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: color_adjust(1.0, 1.0, 1.0),
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                            corner_radius: 0.0,
                        },
                        feather: 0.0,
                        expansion: 0.0,
                        opacity: 0.75,
                        invert: false,
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(3),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                            corner_radius: 0.0,
                        },
                        feather: 0.0,
                        expansion: 0.0,
                        opacity: 0.25,
                        invert: false,
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(4),
                    kind: EffectGraphNodeKind::MaskCombine {
                        left: EffectGraphNodeId(2),
                        right: EffectGraphNodeId(3),
                        mask_op,
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(5),
                    kind: EffectGraphNodeKind::MatteMix {
                        base: EffectGraphNodeId(0),
                        graded: EffectGraphNodeId(1),
                        matte: EffectGraphNodeId(4),
                        amount,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(5)),
        };
        crate::compile_reference_render_graph(graph).expect("compile grade-matte graph")
    }

    #[test]
    fn mask_combine_and_matte_mix_cover_all_ops_on_rgba8_and_float() {
        for (mask_op, coverage, amount) in [
            (crate::mask::MaskOp::Add.into(), 0.75, 1.0),
            (crate::mask::MaskOp::Subtract.into(), 0.5625, 0.5),
            (crate::mask::MaskOp::Intersect.into(), 0.25, 0.625),
            (crate::mask::MaskOp::Difference.into(), 0.5, 1.0),
            (crate::mask::MaskOp::Add.into(), 0.75, 0.0),
            (crate::MaskCombineMode::Screen, 0.8125, 0.65),
            (crate::MaskCombineMode::Multiply, 0.1875, 0.65),
        ] {
            let compiled = grade_matte_graph(mask_op, amount);
            let weight = coverage * amount;
            let float_input = [[0.2, 0.3, 0.4, 0.42]];
            let float_output = apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &float_input,
                ),
                &compiled,
                0,
            )
            .expect("execute float grade matte");
            for channel in 0..3 {
                let expected = float_input[0][channel] * (1.0 + weight);
                assert!((float_output[0][channel] - expected).abs() <= 1.0e-6);
            }
            assert_eq!(float_output[0][3], float_input[0][3]);
            if amount == 0.0 {
                assert_eq!(float_output.pixels(), &float_input);
            }

            let u8_input = [51, 77, 102, 107];
            let u8_output = apply_compiled_effect_graph(&u8_input, 1, 1, &compiled, 0)
                .expect("execute RGBA8 grade matte");
            for channel in 0..3 {
                let base = u8_input[channel] as f32;
                let graded = (base * 2.0).min(255.0);
                let expected = base * (1.0 - weight) + graded * weight;
                assert!((u8_output[channel] as f32 - expected).abs() <= 1.5);
            }
            assert_eq!(u8_output[3], u8_input[3]);
        }
    }

    #[test]
    fn float_multi_input_dissolve_is_frame_dependent_and_cache_safe() {
        let graph = EffectRenderGraph {
            nodes: vec![
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: color_adjust(1.0, 1.0, 1.0),
                    },
                },
                crate::EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::MultiInput {
                        inputs: vec![EffectGraphNodeId(0), EffectGraphNodeId(1)],
                        blend_mode: BlendMode::Dissolve,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };
        let compiled =
            crate::compile_reference_render_graph(graph).expect("compile float multi-input graph");
        let input = vec![[0.75, 0.25, 0.125, 1.0]; 64];

        let first = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(8, 8),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            1,
        )
        .expect("execute first dissolve frame");
        let repeated = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(8, 8),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            1,
        )
        .expect("execute repeated dissolve frame");
        let second = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(8, 8),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            2,
        )
        .expect("execute second dissolve frame");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert_eq!(
            compiled.output_cache_policy(),
            crate::EffectCachePolicy::FrameDependent
        );
        assert_eq!(first, repeated);
        assert_ne!(first, second);
        assert!(first.iter().any(|pixel| pixel[0] > 1.0));
        assert!(first.iter().any(|pixel| pixel[0] < 1.0));
    }

    #[test]
    fn float_gaussian_blur_uses_premultiplied_alpha_and_preserves_hdr_color() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![EffectRenderOp::GaussianBlur { radius: 1.0 }],
        })
        .expect("compile blur graph");
        let input = [
            [0.0, 8.0, 0.0, 0.0],
            [2.0, 0.25, 0.125, 1.0],
            [0.0, 8.0, 0.0, 0.0],
        ];

        let output = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(3, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            0,
        )
        .expect("float blur");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert!(output[0][3] > 0.0 && output[0][3] < 1.0);
        assert!((output[0][0] - 2.0).abs() <= 1.0e-5);
        assert!((output[0][1] - 0.25).abs() <= 1.0e-5);
        assert!((output[1][0] - 2.0).abs() <= 1.0e-5);
        assert!(output[1][3] < 1.0);
    }

    #[test]
    fn all_builtin_unary_effects_execute_without_rgba8_quantization() {
        let lut = crate::Lut3D::identity(2).expect("identity LUT");
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::GaussianBlur { radius: 0.5 },
                EffectRenderOp::Sharpen { amount: 0.5 },
                EffectRenderOp::Vignette { intensity: 0.25, feather: 0.8 },
                EffectRenderOp::ChromaticAberration { amount: 0.25 },
                EffectRenderOp::Grain { amount: 0.2 },
                EffectRenderOp::Lut3D {
                    lut: Arc::new(crate::PreparedLut3D::new(lut)),
                    intensity: 0.5,
                    options: Default::default(),
                },
            ],
        })
        .expect("compile built-in graph");
        let input = vec![[1.5, 0.5, 0.25, 1.0]; 9];

        let first = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(3, 3),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            17,
        )
        .expect("built-in float graph");
        let second = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(3, 3),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            17,
        )
        .expect("deterministic built-in float graph");

        assert!(compiled_effect_graph_supports_rgba_f32(&compiled));
        assert_eq!(first, second);
        assert!(first.iter().all(|pixel| pixel.iter().all(|channel| channel.is_finite())));
        assert!(first.iter().all(|pixel| (pixel[3] - 1.0).abs() <= 1.0e-5));
        assert!(first.iter().any(|pixel| pixel[0] > 1.0));
    }

    #[test]
    fn float_grain_is_frame_dependent_without_clamping_extended_range() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![EffectRenderOp::Grain { amount: 1.0 }],
        })
        .expect("compile grain graph");
        let input = vec![[1.25, -0.1, 0.5, 0.75]; 4];

        let first = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(2, 2),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            1,
        )
        .expect("grain frame one");
        let second = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(2, 2),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &compiled,
            2,
        )
        .expect("grain frame two");

        assert_ne!(first, second);
        assert!(first.iter().all(|pixel| (pixel[3] - 0.75).abs() <= f32::EPSILON));
        assert!(first.iter().any(|pixel| pixel[0] > 1.0));
        assert!(first.iter().any(|pixel| pixel[1] < 0.0));
    }

    #[test]
    fn float_effect_graph_rejects_mismatched_input_extent() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![color_adjust(0.0, 1.0, 1.0)],
        })
        .expect("compile color adjust graph");

        let err = apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(1, 1),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &[],
            ),
            &compiled,
            0,
        )
        .expect_err("input extent mismatch");

        assert!(matches!(
            err,
            EffectFloatExecutionError::FrameContract(
                crate::EffectFloatFrameError::ExtentMismatch { expected: 1, actual: 0 }
            )
        ));
    }
}

#[cfg(test)]
mod effect_pass_mix_contracts {
    use super::*;

    fn graph(blur: bool) -> Arc<CompiledEffectGraph> {
        let mut builder = crate::EffectGraphBuilderState::new();
        if blur {
            builder.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
        }
        crate::compile_reference_render_graph(builder.finish()).expect("actual compiled graph")
    }
    fn view<'a>(pixel: &'a [[f32; 4]]) -> crate::EffectFloatFrameView<'a> {
        crate::EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixel,
        )
    }
    fn pass(
        entry: u8,
        graph: &CompiledEffectGraph,
        amount: f32,
        policy: mondrian_core::EffectPassBlendPolicy,
    ) -> [f32; 4] {
        let pixels = [[-0.5, 3.0, 0.8, 0.5]];
        let mut session = EffectExecutionSession::default();
        let mut control = crate::EffectProcessorControl::uncancelled();
        let result = match entry {
            0 => session.apply_compiled_pass_rgba_f32(
                view(&pixels),
                graph,
                amount,
                policy,
                0,
                &mut control,
            ),
            1 => session.apply_compiled_pass_rgba_f32_owned(
                view(&pixels).to_owned().expect("owner"),
                graph,
                amount,
                policy,
                0,
                &mut control,
            ),
            2 => session.apply_compiled_pass_rgba_f32_with_domain_processor(
                view(&pixels),
                graph,
                amount,
                policy,
                0,
                EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint([29; 32]),
                |_, _| panic!("scene linear requires no domain conversion"),
                &mut control,
            ),
            3 => session.apply_compiled_pass_rgba_f32_owned_with_domain_processor(
                view(&pixels).to_owned().expect("owner"),
                graph,
                amount,
                policy,
                0,
                EffectDomainProcessorCacheKey::from_complete_semantic_fingerprint([29; 32]),
                |_, _| panic!("scene linear requires no domain conversion"),
                &mut control,
            ),
            _ => panic!("exact four public entries"),
        }
        .expect("real adjustment execution");
        assert_eq!(
            result.alpha(),
            mondrian_core::ColorFrameAlpha::StraightCoverage
        );
        result.pixels()[0]
    }
    #[test]
    fn effect_pass_mix_constant_preserves_coverage_across_all_float_entries() {
        let blur = graph(true);
        let identity = graph(false);
        for entry in 0..4 {
            for amount in [0.0, 0.125, 0.4, 1.0] {
                let expected = [-0.5, 3.0, 0.8, 0.5];
                for compiled in [&identity, &blur] {
                    let actual = pass(
                        entry,
                        compiled,
                        amount,
                        mondrian_core::EffectPassBlendPolicy::Mix,
                    );
                    for (actual, expected) in actual.into_iter().zip(expected) {
                        assert!(
                            (actual - expected).abs() < 1e-6,
                            "entry={entry} amount={amount} actual={actual} expected={expected}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn effect_pass_mix_explicit_normal_keeps_over_for_identity_graph() {
        let identity = graph(false);
        for entry in 0..4 {
            for amount in [0.125_f32, 0.4, 1.0] {
                let source_alpha = 0.5_f64 * f64::from(amount);
                let expected_alpha = source_alpha + 0.5 * (1.0 - source_alpha);
                let actual = pass(
                    entry,
                    &identity,
                    amount,
                    mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Normal),
                );
                assert!(
                    (f64::from(actual[3]) - expected_alpha).abs() < 1e-6,
                    "entry={entry} explicit over law"
                );
                for (actual, expected) in actual[..3].iter().zip([-0.5_f32, 3.0, 0.8]) {
                    assert!((*actual - expected).abs() < 1e-6);
                }
            }
        }
    }
    #[test]
    fn effect_pass_mix_encoded_constant_preserves_coverage_without_override() {
        let pixel = [40_u8, 100, 200, 128];
        for amount in [0.125, 0.4, 1.0] {
            let mut output = Vec::new();
            crate::adjustment::blend_adjustment_result(
                &pixel,
                &pixel,
                1,
                1,
                amount,
                mondrian_core::EffectPassBlendPolicy::Mix,
                &mut output,
            );
            assert_eq!(
                output, pixel,
                "encoded implicit mix must not composite a second copy"
            );
        }
    }
}

#[cfg(test)]
mod image_scale_cache_tests {
    use super::*;

    #[test]
    fn cached_float_output_cannot_bypass_actual_unit_scale_admission() {
        let graph = crate::image_scale_admission_tests::cacheable_unit_graph();
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [mondrian_core::Rational::new(1, 2); 2],
        )
        .unwrap();
        let input = crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            sampling,
            vec![[0.25, 0.5, 0.75, 1.0]],
        )
        .unwrap();
        let key = effect_output_cache_key_f32(input.view(), &graph, 0, None)
            .expect("the injected entry is eligible for normal output lookup");
        let mut session = EffectExecutionSession::default();
        session.put_float_output(key.clone(), input.clone());
        assert!(session.get_float_output(&key).is_some());
        assert_eq!(
            session
                .apply_compiled_rgba_f32(
                    input.view(),
                    &graph,
                    0,
                    &mut crate::EffectProcessorControl::uncancelled(),
                )
                .unwrap_err(),
            EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::ImageScaleNotAdmitted {
                    requirement: crate::EffectImageScaleRequirement::Unit,
                    actual_sampling: sampling,
                },
            )
        );
        assert!(
            session.get_float_output(&key).is_some(),
            "refusal does not mutate retained cache"
        );
        assert_eq!(session.diagnostics().processor_instances, 0);
    }
}

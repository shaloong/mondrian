use mondrian_core::{
    timeline_data::{
        AlphaInterpretation, ClipContent, FieldOrder, FlatActiveClip, FlatVideoTransition,
        FlatVideoTransitionDefinition, FlatVisualItem, NestedColorProcessing, PixelAspectRatio,
        RenderPlanSource, TimelineClipEndpointContext, TimelineClipExecutionRef,
    },
    types::{AssetId, BlendMode, Color, ColorSpace, FramePosition, Rational, SequenceId},
    ColorEncodingSpec, EvaluatedBasicTitle, MondrianError, Result, TimelineTime, WorkingColorSpace,
};
use mondrian_effects::{CompiledEffectGraph, EffectExecutionSession};
use std::sync::Arc;

use crate::prepared_visual_program::{PreparedVisualProgram, TimelineRegisteredTransitionPlan};

/// Why a sequence is being evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineRenderIntent {
    /// Interactive viewer preview.
    Preview,
    /// Final timeline export.
    Export,
    /// Full-raster working-space program prepared for scheduled reference output.
    ReferenceOutput,
    /// Thumbnail or low-cost still generation.
    Thumbnail,
    /// Non-presentational analysis such as diagnostics or media collection.
    Analysis,
}

/// Quality target for a sequence evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineRenderQuality {
    /// Favor responsiveness; frame dropping and lower-resolution work are allowed.
    Interactive,
    /// Favor approximate visual fidelity at reduced cost.
    Draft,
    /// Favor final-quality correctness.
    Final,
}

/// Color target expected by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineRenderColorTarget {
    /// Output is intended for display/viewer presentation.
    Display,
    /// Output is intended for encoded export.
    Export,
    /// Output stays in timeline working space for downstream processing.
    Working,
}

/// Render settings that alter execution without changing timeline semantics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineRenderSettings {
    /// Resolution scale relative to the sequence frame size.
    pub resolution_scale: f32,
    /// Requested quality level.
    pub quality: TimelineRenderQuality,
    /// Expected color target.
    pub color_target: TimelineRenderColorTarget,
    /// Whether a scheduler may skip late frames for this request.
    pub allow_frame_drop: bool,
}

impl TimelineRenderSettings {
    /// Settings for an interactive preview request.
    pub fn preview(resolution_scale: f32) -> Self {
        Self {
            resolution_scale: normalize_resolution_scale(resolution_scale),
            quality: TimelineRenderQuality::Interactive,
            color_target: TimelineRenderColorTarget::Display,
            allow_frame_drop: true,
        }
    }

    /// Settings for final export.
    pub fn export() -> Self {
        Self {
            resolution_scale: 1.0,
            quality: TimelineRenderQuality::Final,
            color_target: TimelineRenderColorTarget::Export,
            allow_frame_drop: false,
        }
    }

    /// Settings for full-raster reference-output preparation.
    ///
    /// The result remains in working space because the dedicated Reference
    /// Output Program applies the exact Program Output transform and signal
    /// packing after Timeline compositing.
    pub fn reference_output() -> Self {
        Self {
            resolution_scale: 1.0,
            quality: TimelineRenderQuality::Final,
            color_target: TimelineRenderColorTarget::Working,
            allow_frame_drop: false,
        }
    }

    /// Settings for timeline diagnostics and non-presentational analysis.
    pub fn analysis() -> Self {
        Self {
            resolution_scale: 1.0,
            quality: TimelineRenderQuality::Final,
            color_target: TimelineRenderColorTarget::Working,
            allow_frame_drop: false,
        }
    }
}

/// A request to evaluate one exact visual sample into a render plan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineEvaluationRequest {
    /// Exact Sequence-local progressive-frame or half-frame field position.
    ///
    /// Evaluation rejects a negative position or a time base other than the
    /// source Sequence Evaluation Grid or its exact doubled field grid. The
    /// renderer never rounds a field instant back to an authored frame.
    pub position: FramePosition,
    /// Caller intent.
    pub intent: TimelineRenderIntent,
    /// Execution settings for the request.
    pub settings: TimelineRenderSettings,
}

impl TimelineEvaluationRequest {
    /// Build a preview evaluation request.
    pub fn preview(position: FramePosition, resolution_scale: f32) -> Self {
        Self {
            position,
            intent: TimelineRenderIntent::Preview,
            settings: TimelineRenderSettings::preview(resolution_scale),
        }
    }

    /// Build an export evaluation request.
    pub fn export(position: FramePosition) -> Self {
        Self {
            position,
            intent: TimelineRenderIntent::Export,
            settings: TimelineRenderSettings::export(),
        }
    }

    /// Build a full-raster reference-output evaluation request.
    pub fn reference_output(position: FramePosition) -> Self {
        Self {
            position,
            intent: TimelineRenderIntent::ReferenceOutput,
            settings: TimelineRenderSettings::reference_output(),
        }
    }

    /// Build an analysis evaluation request.
    pub fn analysis(position: FramePosition) -> Self {
        Self {
            position,
            intent: TimelineRenderIntent::Analysis,
            settings: TimelineRenderSettings::analysis(),
        }
    }
}

/// Diagnostics captured while evaluating a timeline frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimelineEvaluationDiagnostics {
    /// Ordered visual items returned by the source at the requested time.
    pub active_visual_items: usize,
    /// Render-plan elements emitted after filtering.
    pub emitted_elements: usize,
    /// Active clips skipped because effective opacity was zero.
    pub skipped_zero_opacity: usize,
    /// Active clips skipped because required render data was incomplete.
    pub skipped_unrenderable: usize,
}

/// A complete evaluation result for one sequence frame.
#[derive(Debug, Clone)]
pub struct TimelineRenderPlan {
    /// Exact nonnegative Sequence-local position evaluated by this plan.
    pub position: FramePosition,
    /// Caller intent.
    pub intent: TimelineRenderIntent,
    /// Execution settings.
    pub settings: TimelineRenderSettings,
    /// Ordered render elements from bottom to top.
    pub elements: Vec<TimelineRenderPlanElement>,
    /// Evaluation diagnostics.
    pub diagnostics: TimelineEvaluationDiagnostics,
}

impl TimelineRenderPlan {
    /// Return whether the plan contains no renderable elements.
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Return the number of renderable elements.
    pub fn len(&self) -> usize {
        self.elements.len()
    }
}

#[derive(Debug, Clone)]
pub struct TimelineMediaPlan {
    /// Exact prepared placement and endpoint identity.
    pub placement: TimelineClipExecutionRef,
    pub asset_id: AssetId,
    pub color_space_override: Option<ColorSpace>,
    pub pixel_aspect_ratio_override: Option<PixelAspectRatio>,
    pub field_order_override: Option<FieldOrder>,
    pub alpha_interpretation: AlphaInterpretation,
    /// Optional authored interpretation grid used for every current or
    /// historical decode target.
    pub frame_rate_override: Option<Rational>,
    /// Exact source-domain decode target after any explicit interpretation grid.
    pub source_sample: mondrian_core::SourceSampleTarget,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub transform: [f32; 6],
    pub effect_graph: Arc<CompiledEffectGraph>,
    pub frame_seed: i64,
    /// Whether to auto tone-map media to working color space.
    pub auto_tone_map: bool,
}

#[derive(Debug, Clone)]
pub struct TimelineAdjustmentPlan {
    /// Exact prepared placement identity. Temporal Adjustment execution is
    /// currently rejected because it has no single source value.
    pub placement: TimelineClipExecutionRef,
    pub effect_graph: Arc<CompiledEffectGraph>,
    pub opacity: f32,
    /// Sole lowering of the canonical resolved Adjustment mode.
    pub blend_policy: mondrian_core::EffectPassBlendPolicy,
    pub frame_seed: i64,
}

/// Full-composite Sequence grade evaluated once after every visual item.
#[derive(Debug, Clone)]
pub struct TimelineGradePlan {
    pub effect_graph: Arc<CompiledEffectGraph>,
    pub frame_seed: i64,
}

#[derive(Debug, Clone)]
pub struct TimelineSolidColorPlan {
    /// Exact prepared placement and endpoint identity.
    pub placement: TimelineClipExecutionRef,
    /// Authored constant input, or unobservable clear staging when the frozen
    /// graph has no Source edge. The placement still names its original Clip.
    pub color: Color,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub transform: [f32; 6],
    pub effect_graph: Arc<CompiledEffectGraph>,
    pub frame_seed: i64,
}

/// Evaluated sequence-local Basic Title source.
#[derive(Debug, Clone)]
pub struct TimelineBasicTitlePlan {
    /// Exact prepared placement and endpoint identity.
    pub placement: TimelineClipExecutionRef,
    /// Typed title semantics evaluated at the Clip's exact visual author time.
    pub title: EvaluatedBasicTitle,
    /// Clip opacity evaluated at the same author time.
    pub opacity: f32,
    /// Clip blend mode used by ordinary Timeline compositing.
    pub blend_mode: BlendMode,
    /// Clip source-to-Sequence affine transform.
    pub transform: [f32; 6],
    /// Compiled ordered visual Effect graph applied after title generation.
    pub effect_graph: Arc<CompiledEffectGraph>,
    /// Deterministic per-frame seed shared with other Clip content types.
    pub frame_seed: i64,
}

#[derive(Debug, Clone)]
pub struct TimelineNestedSequencePlan {
    /// Exact prepared parent placement and endpoint identity.
    pub placement: TimelineClipExecutionRef,
    pub sequence_id: SequenceId,
    /// Exact child-Sequence-local source time; consumers resolve the child grid.
    pub source_sample: mondrian_core::SourceSampleTarget,
    pub color_processing: NestedColorProcessing,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub transform: [f32; 6],
    pub effect_graph: Arc<CompiledEffectGraph>,
    pub frame_seed: i64,
}

impl TimelineNestedSequencePlan {
    /// Raw child production, independently of this Clip's effects and placement.
    pub fn temporal_source(&self) -> crate::TimelineTemporalSource {
        crate::TimelineTemporalSource::NestedSequence {
            sequence_id: self.sequence_id,
            source_sample: self.source_sample,
            color_processing: self.color_processing,
        }
    }
}

/// One renderable endpoint of a two-input visual Transition.
#[derive(Debug, Clone)]
pub enum TimelineTransitionInputPlan {
    /// A disabled endpoint contributes transparent scene-linear coverage.
    Transparent,
    /// File-backed media evaluated at the Transition's exact source demand.
    Media(TimelineMediaPlan),
    /// A generated solid evaluated through its Clip processing.
    SolidColor(TimelineSolidColorPlan),
    /// A generated Basic Title evaluated through its Clip processing.
    BasicTitle(TimelineBasicTitlePlan),
    /// A child Sequence evaluated before the parent Transition.
    NestedSequence(TimelineNestedSequencePlan),
}

/// Scene-linear, coverage-correct Cross Dissolve plan.
#[derive(Debug, Clone)]
pub struct TimelineCrossDissolvePlan {
    /// Stable author Transition identity retained for historical endpoint
    /// sampling.
    pub transition_id: mondrian_core::VideoTransitionId,
    /// Earlier editorial endpoint after Clip-local evaluation.
    pub left: TimelineTransitionInputPlan,
    /// Later editorial endpoint after Clip-local evaluation.
    pub right: TimelineTransitionInputPlan,
    /// Double coefficient derived from exact author time. Only built-in
    /// Float32 kernel lowering may narrow it; plugin adapters retain Double.
    pub progress: f64,
}

#[derive(Debug, Clone)]
pub enum TimelineRenderPlanElement {
    Media(TimelineMediaPlan),
    Adjustment(TimelineAdjustmentPlan),
    SolidColor(TimelineSolidColorPlan),
    BasicTitle(TimelineBasicTitlePlan),
    NestedSequence(TimelineNestedSequencePlan),
    /// A two-input operation occupying one position in the Track stack.
    CrossDissolve(Box<TimelineCrossDissolvePlan>),
    /// Registered two-input operation; endpoints are materialized only on demand.
    RegisteredTransition(Box<TimelineRegisteredTransitionPlan>),
    /// Explicit full-composite grade; never masquerades as a Clip placement.
    TimelineGrade(TimelineGradePlan),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineColorDiagnostic {
    pub asset_id: AssetId,
    pub input_color_space_override: Option<ColorSpace>,
    pub input_encoding_override: Option<ColorEncodingSpec>,
    pub working_color_space: WorkingColorSpace,
    pub output_color_space: ColorSpace,
    pub output_encoding: ColorEncodingSpec,
    /// OCIO display used for presentation, when the caller is collecting display diagnostics.
    pub ocio_display: Option<String>,
    /// OCIO view used for presentation, when the caller is collecting display diagnostics.
    pub ocio_view: Option<String>,
    pub tone_map: bool,
    pub pixel_aspect_ratio_override: Option<PixelAspectRatio>,
    pub field_order_override: Option<FieldOrder>,
    pub alpha_interpretation: AlphaInterpretation,
    pub source_time: TimelineTime,
}

#[cfg(test)]
pub(crate) fn collect_timeline_color_diagnostics(
    source: &dyn RenderPlanSource,
    timeline_frame: i64,
    working_color_space: WorkingColorSpace,
    output_color_space: ColorSpace,
) -> Result<Vec<TimelineColorDiagnostic>> {
    collect_timeline_color_diagnostics_with_display_view(
        source,
        timeline_frame,
        working_color_space,
        output_color_space,
        None,
        None,
    )
}

/// Collect color diagnostics and attach the caller's resolved OCIO display/view.
#[cfg(test)]
pub(crate) fn collect_timeline_color_diagnostics_with_display_view(
    source: &dyn RenderPlanSource,
    timeline_frame: i64,
    working_color_space: WorkingColorSpace,
    output_color_space: ColorSpace,
    ocio_display: Option<&str>,
    ocio_view: Option<&str>,
) -> Result<Vec<TimelineColorDiagnostic>> {
    Ok(evaluate_timeline_render_plan(
        source,
        TimelineEvaluationRequest::analysis(FramePosition::new(
            timeline_frame,
            source.source_time_base(),
        )),
    )?
    .elements
    .into_iter()
    .flat_map(|element| {
        let mut diagnostics = Vec::with_capacity(2);
        match element {
            TimelineRenderPlanElement::Media(media) => {
                diagnostics.push(timeline_media_color_diagnostic(
                    &media,
                    working_color_space,
                    output_color_space,
                    ocio_display,
                    ocio_view,
                ))
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                for input in [transition.left, transition.right] {
                    if let TimelineTransitionInputPlan::Media(media) = input {
                        diagnostics.push(timeline_media_color_diagnostic(
                            &media,
                            working_color_space,
                            output_color_space,
                            ocio_display,
                            ocio_view,
                        ));
                    }
                }
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::BasicTitle(_)
            | TimelineRenderPlanElement::NestedSequence(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
        diagnostics
    })
    .collect())
}

#[cfg(test)]
fn timeline_media_color_diagnostic(
    media: &TimelineMediaPlan,
    working_color_space: WorkingColorSpace,
    output_color_space: ColorSpace,
    ocio_display: Option<&str>,
    ocio_view: Option<&str>,
) -> TimelineColorDiagnostic {
    TimelineColorDiagnostic {
        asset_id: media.asset_id,
        input_color_space_override: media.color_space_override,
        input_encoding_override: media.color_space_override.map(ColorSpace::encoding),
        working_color_space,
        output_color_space,
        output_encoding: output_color_space.encoding(),
        ocio_display: ocio_display.map(str::to_owned),
        ocio_view: ocio_view.map(str::to_owned),
        tone_map: media.auto_tone_map,
        pixel_aspect_ratio_override: media.pixel_aspect_ratio_override,
        field_order_override: media.field_order_override,
        alpha_interpretation: media.alpha_interpretation,
        source_time: media.source_sample.time(),
    }
}

/// Evaluate one timeline frame into a typed render plan and diagnostics.
#[cfg(test)]
pub(crate) fn evaluate_timeline_render_plan(
    source: &dyn RenderPlanSource,
    request: TimelineEvaluationRequest,
) -> Result<TimelineRenderPlan> {
    let mut effects = DirectClipEffectResolver {
        working_color_space: source.source_working_color_space(),
    };
    evaluate_timeline_render_plan_with_effects(source, request, &mut effects)
}

/// Evaluate one frame through a revision-bound visual program without retaining
/// dynamic topology.
///
/// This remains a scalar/reference path for tests and diagnostics. Production
/// Preview and Export use [`evaluate_prepared_visual_program_with_session`] so
/// every reusable execution resource remains inside an explicit owner Session.
pub fn evaluate_prepared_visual_program(
    program: &PreparedVisualProgram,
    request: TimelineEvaluationRequest,
) -> Result<TimelineRenderPlan> {
    let mut effects = PreparedClipEffectResolver { program };
    evaluate_timeline_render_plan_with_effects(program.schedule(), request, &mut effects)
}

/// Evaluate one prepared visual frame while retaining dynamic Effect topology
/// only in the caller's explicit execution Session.
///
/// Production Preview and Export must use this entry point through their
/// owner-scoped compositor scratch. [`evaluate_prepared_visual_program`] is the
/// uncached scalar/reference entry point.
pub fn evaluate_prepared_visual_program_with_session(
    program: &PreparedVisualProgram,
    request: TimelineEvaluationRequest,
    session: &mut EffectExecutionSession,
) -> Result<TimelineRenderPlan> {
    let mut effects = SessionPreparedClipEffectResolver { program, session };
    evaluate_timeline_render_plan_with_effects(program.schedule(), request, &mut effects)
}

/// Plan one admitted Transition's exact input through its original frozen
/// endpoint, including Clip processing, pose, opacity and source mapping.
///
/// `sequence_time` is in the owning Sequence's domain. It may lie outside the
/// current Transition interval: temporal reads must retain the selected side,
/// not resolve whichever Transition happens to be active at that other time.
/// The caller retains the same execution Session. Pixel materialization and
/// composition over the correct incoming backdrop remain the existing
/// compositor's responsibility; this does not admit an unavailable Transition.
/// `grid` retains the caller's Sequence frame or field grid, including seeds
/// for exact and off-grid temporal requests. Requested time may be negative.
pub fn evaluate_prepared_transition_endpoint(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
    session: &mut EffectExecutionSession,
) -> Result<TimelineTransitionInputPlan> {
    evaluate_prepared_transition_endpoint_with_effects(
        program,
        placement,
        sequence_time,
        grid,
        &mut SessionPreparedClipEffectResolver { program, session },
    )
}

/// The same canonical endpoint compiler while the enclosing invocation owns
/// the processor bank. It evaluates immutable author state without constructing
/// another Session or retaining a second topology cache.
pub fn evaluate_prepared_transition_endpoint_uncached(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<TimelineTransitionInputPlan> {
    evaluate_prepared_transition_endpoint_with_effects(
        program,
        placement,
        sequence_time,
        grid,
        &mut PreparedClipEffectResolver { program },
    )
}

fn evaluate_prepared_transition_endpoint_with_effects(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineTransitionInputPlan> {
    let clip = validate_transition_endpoint_position(program, placement, sequence_time, grid)?;
    compile_transition_input(
        clip,
        placement.endpoint,
        program.schedule(),
        crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
        &mut TimelineEvaluationDiagnostics::default(),
        effects,
    )
}

fn validate_transition_endpoint_position(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<FlatActiveClip> {
    let transition_id = match placement.endpoint {
        TimelineClipEndpointContext::TransitionLeft { transition_id }
        | TimelineClipEndpointContext::TransitionRight { transition_id } => transition_id,
        TimelineClipEndpointContext::Ordinary => {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "compile_video_transition_input".to_owned(),
                reason: "Transition input requires an exact endpoint reference".to_owned(),
            });
        }
    };
    let source = program.schedule();
    // Validate the grid through the ordinary evaluator without imposing its
    // nonnegative current-frame restriction on historical endpoint requests.
    validate_timeline_evaluation_position(source, FramePosition::new(0, grid))?;
    let clip = source.clip_at_sequence_time(placement, sequence_time)?;
    program.ensure_transition_input_definition_ready(transition_id)?;
    Ok(clip)
}

/// Compile one complete Transition input using the original visual compiler.
///
/// Elements are ordered incoming lower Tracks followed by the selected original
/// endpoint. Feed them through the ordinary source resolution and compositor,
/// on the same execution Session and resource grant. They are an input subplan,
/// not a complete Timeline frame: the consumer Track, higher Tracks and final
/// Sequence grade are excluded. Exact off-grid and negative historical times
/// remain legal; materialization and simultaneous backing admission are still
/// the caller's responsibility.
pub fn evaluate_prepared_transition_input_elements(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
    session: &mut EffectExecutionSession,
) -> Result<Vec<TimelineRenderPlanElement>> {
    evaluate_prepared_transition_input_elements_with_effects(
        program,
        placement,
        sequence_time,
        grid,
        &mut SessionPreparedClipEffectResolver { program, session },
    )
}

/// Compile the same complete input while an enclosing invocation already owns
/// the mutable processor bank. Uses the original immutable program and compiler;
/// it does not create a Session or retain dynamic topology. Original frame
/// authority, source resolution and pixel admission remain the caller's job.
pub fn evaluate_prepared_transition_input_elements_uncached(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<Vec<TimelineRenderPlanElement>> {
    evaluate_prepared_transition_input_elements_with_effects(
        program,
        placement,
        sequence_time,
        grid,
        &mut PreparedClipEffectResolver { program },
    )
}

/// Compile only the original lower-Track prefix for a Transition input at an
/// exact historical time. Endpoint FX are not lowered or run by this request.
/// Frozen source materialization and the original job/bank remain the caller's.
pub fn evaluate_prepared_transition_backdrop_elements_uncached(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<Vec<TimelineRenderPlanElement>> {
    validate_timeline_evaluation_position(program.schedule(), FramePosition::new(0, grid))?;
    let transition_id = match placement.endpoint {
        TimelineClipEndpointContext::TransitionLeft { transition_id }
        | TimelineClipEndpointContext::TransitionRight { transition_id } => transition_id,
        TimelineClipEndpointContext::Ordinary => {
            return Err(MondrianError::WorkflowStepFailed {
                step_id: "compile_video_transition_input".into(),
                reason: "Transition backdrop requires its original boundary".into(),
            })
        }
    };
    program.ensure_transition_input_definition_ready(transition_id)?;
    compile_transition_backdrop(
        program,
        placement,
        sequence_time,
        grid,
        &mut PreparedClipEffectResolver { program },
    )
}

/// Compile the original named occurrence's common lower stack without selecting
/// or evaluating either endpoint. Historical requests retain this boundary even
/// if another Transition is active on its Track at the requested Sequence time.
pub fn evaluate_prepared_registered_transition_backdrop_uncached(
    program: &PreparedVisualProgram,
    binding: &mondrian_effects::EffectProcessorNamedInputBinding,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<Vec<TimelineRenderPlanElement>> {
    let id = program.validate_transition_input_binding(binding)?;
    validate_timeline_evaluation_position(program.schedule(), FramePosition::new(0, grid))?;
    compile_visual_items(
        program.schedule().flat_visual_items_below_transition_at(id, sequence_time)?,
        program.schedule(),
        sequence_time,
        crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
        &mut TimelineEvaluationDiagnostics::default(),
        &mut PreparedClipEffectResolver { program },
    )
}

pub(crate) fn compile_prepared_adjustment_backdrop(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
) -> Result<Vec<TimelineRenderPlanElement>> {
    let schedule = program.schedule();
    validate_timeline_evaluation_position(schedule, FramePosition::new(0, grid))?;
    compile_visual_items(
        schedule.flat_visual_items_before_adjustment_at(placement, sequence_time)?,
        schedule,
        sequence_time,
        crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
        &mut TimelineEvaluationDiagnostics::default(),
        &mut PreparedClipEffectResolver { program },
    )
}

fn compile_transition_backdrop(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Vec<TimelineRenderPlanElement>> {
    let source = program.schedule();
    compile_visual_items(
        source.flat_visual_items_below_clip_at(placement, sequence_time)?,
        source,
        sequence_time,
        crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
        &mut TimelineEvaluationDiagnostics::default(),
        effects,
    )
}

fn evaluate_prepared_transition_input_elements_with_effects(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    grid: Rational,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Vec<TimelineRenderPlanElement>> {
    // Reuse the parent/side/grid admission before planning any dependency.
    let endpoint = evaluate_prepared_transition_endpoint_with_effects(
        program,
        placement,
        sequence_time,
        grid,
        effects,
    )?;
    let mut elements =
        compile_transition_backdrop(program, placement, sequence_time, grid, effects)?;
    let endpoint = match endpoint {
        TimelineTransitionInputPlan::Transparent => None,
        TimelineTransitionInputPlan::Media(plan) => Some(TimelineRenderPlanElement::Media(plan)),
        TimelineTransitionInputPlan::SolidColor(plan) => {
            Some(TimelineRenderPlanElement::SolidColor(plan))
        }
        TimelineTransitionInputPlan::BasicTitle(plan) => {
            Some(TimelineRenderPlanElement::BasicTitle(plan))
        }
        TimelineTransitionInputPlan::NestedSequence(plan) => {
            Some(TimelineRenderPlanElement::NestedSequence(plan))
        }
    };
    if let Some(endpoint) = endpoint {
        elements.push(endpoint);
    }
    Ok(elements)
}

trait ClipEffectResolver {
    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>>;

    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        let _ = placement;
        Ok(graph.requires_source_image())
    }

    fn evaluate_timeline_grade(
        &mut self,
        sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>>;

    fn admit_transition(&mut self, transition: &FlatVideoTransition) -> Result<()>;

    fn registered_transition(
        &mut self,
        id: mondrian_core::VideoTransitionId,
        time: TimelineTime,
        seed: i64,
    ) -> Result<TimelineRegisteredTransitionPlan> {
        let _ = (time, seed);
        Err(MondrianError::WorkflowStepFailed {
            step_id: "compile_video_transition".into(),
            reason: format!("Transition {id} has no frozen registered evaluator"),
        })
    }
}

#[cfg(test)]
struct DirectClipEffectResolver {
    working_color_space: WorkingColorSpace,
}

#[cfg(test)]
impl ClipEffectResolver for DirectClipEffectResolver {
    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>> {
        mondrian_effects::compile_clip_effect_graph(
            &clip.effects,
            &clip.masks,
            clip.clip_time,
            self.working_color_space,
        )
        .map_err(|error| MondrianError::EffectGraphEvaluationFailed { reason: error.to_string() })
    }

    fn evaluate_timeline_grade(
        &mut self,
        _sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        Ok(None)
    }

    fn admit_transition(&mut self, transition: &FlatVideoTransition) -> Result<()> {
        validate_flat_transition_definition(transition)
    }
}

struct PreparedClipEffectResolver<'a> {
    program: &'a PreparedVisualProgram,
}

impl ClipEffectResolver for PreparedClipEffectResolver<'_> {
    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        self.program.clip_requires_source_image(placement, graph)
    }
    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>> {
        self.program.evaluate_clip_effects(clip.clip_id, clip.clip_time)
    }

    fn evaluate_timeline_grade(
        &mut self,
        sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        self.program.evaluate_timeline_grade(sequence_time)
    }

    fn admit_transition(&mut self, transition: &FlatVideoTransition) -> Result<()> {
        self.program.ensure_transition_input_definition_ready(transition.transition_id)
    }

    fn registered_transition(
        &mut self,
        id: mondrian_core::VideoTransitionId,
        time: TimelineTime,
        seed: i64,
    ) -> Result<TimelineRegisteredTransitionPlan> {
        self.program.evaluate_registered_transition_at(
            id,
            time,
            seed,
            self.program.schedule().transition_input_nominal_ranges(id)?,
        )
    }
}

struct SessionPreparedClipEffectResolver<'a> {
    program: &'a PreparedVisualProgram,
    session: &'a mut EffectExecutionSession,
}

impl ClipEffectResolver for SessionPreparedClipEffectResolver<'_> {
    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        self.program.clip_requires_source_image(placement, graph)
    }
    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>> {
        self.program
            .evaluate_clip_effects_with_session(clip.clip_id, clip.clip_time, self.session)
    }

    fn evaluate_timeline_grade(
        &mut self,
        sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        self.program.evaluate_timeline_grade_with_session(sequence_time, self.session)
    }

    fn admit_transition(&mut self, transition: &FlatVideoTransition) -> Result<()> {
        self.program.ensure_transition_input_definition_ready(transition.transition_id)
    }

    fn registered_transition(
        &mut self,
        id: mondrian_core::VideoTransitionId,
        time: TimelineTime,
        seed: i64,
    ) -> Result<TimelineRegisteredTransitionPlan> {
        self.program.evaluate_registered_transition_at(
            id,
            time,
            seed,
            self.program.schedule().transition_input_nominal_ranges(id)?,
        )
    }
}

pub(crate) fn validate_timeline_evaluation_position(
    source: &dyn RenderPlanSource,
    position: FramePosition,
) -> Result<TimelineTime> {
    let expected_time_base = source.source_time_base();
    let field_time_base = Rational::new(
        expected_time_base.num,
        expected_time_base
            .den
            .checked_mul(2)
            .ok_or_else(|| MondrianError::WorkflowStepFailed {
                step_id: "evaluate_timeline_render_plan".to_owned(),
                reason: format!(
                    "Sequence {} field evaluation grid overflowed",
                    source.source_sequence_id()
                ),
            })?,
    );
    if position.time_base != expected_time_base && position.time_base != field_time_base {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "evaluate_timeline_render_plan".to_owned(),
            reason: format!(
                "evaluation position grid {} does not match Sequence {} frame grid {} or field grid {}",
                position.time_base,
                source.source_sequence_id(),
                expected_time_base,
                field_time_base,
            ),
        });
    }
    if position.frame < 0 {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "evaluate_timeline_render_plan".to_owned(),
            reason: format!(
                "evaluation position frame {} is negative for Sequence {}",
                position.frame,
                source.source_sequence_id()
            ),
        });
    }
    Ok(TimelineTime::from_frame_position(position)?)
}

fn evaluate_timeline_render_plan_with_effects(
    source: &dyn RenderPlanSource,
    request: TimelineEvaluationRequest,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineRenderPlan> {
    let current_time = validate_timeline_evaluation_position(source, request.position)?;
    let active = source.flat_visual_items_at(current_time)?;
    let mut diagnostics = TimelineEvaluationDiagnostics {
        active_visual_items: active.len(),
        ..Default::default()
    };
    let mut elements = compile_visual_items(
        active,
        source,
        current_time,
        request.position.frame,
        &mut diagnostics,
        effects,
    )?;

    if let Some(effect_graph) = effects.evaluate_timeline_grade(current_time)? {
        elements.push(TimelineRenderPlanElement::TimelineGrade(
            TimelineGradePlan { effect_graph, frame_seed: request.position.frame },
        ));
    }

    diagnostics.emitted_elements = elements.len();

    Ok(TimelineRenderPlan {
        position: request.position,
        intent: request.intent,
        settings: request.settings,
        elements,
        diagnostics,
    })
}

fn compile_visual_items(
    active: Vec<FlatVisualItem>,
    source: &dyn RenderPlanSource,
    sequence_time: TimelineTime,
    frame_seed: i64,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Vec<TimelineRenderPlanElement>> {
    let mut elements = Vec::with_capacity(active.len());
    for item in active {
        match item {
            FlatVisualItem::Clip(clip) => {
                if let Some(element) = compile_flat_clip(
                    clip,
                    TimelineClipEndpointContext::Ordinary,
                    source,
                    frame_seed,
                    diagnostics,
                    effects,
                )? {
                    elements.push(element);
                }
            }
            FlatVisualItem::Transition(transition) => {
                elements.push(compile_transition(
                    *transition,
                    source,
                    sequence_time,
                    frame_seed,
                    diagnostics,
                    effects,
                )?);
            }
        }
    }

    Ok(elements)
}

fn compile_transition(
    transition: FlatVideoTransition,
    source: &dyn RenderPlanSource,
    sequence_time: TimelineTime,
    timeline_frame: i64,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineRenderPlanElement> {
    effects.admit_transition(&transition)?;
    match &transition.definition.definition {
        FlatVideoTransitionDefinition::CrossDissolve => {
            let mondrian_core::timeline_data::FlatVideoTransitionInputs::Evaluated { left, right } =
                transition.inputs
            else {
                return Err(MondrianError::WorkflowStepFailed {
                    step_id: "compile_video_transition".into(),
                    reason: "built-in Transition is missing its evaluated current inputs".into(),
                });
            };
            let left = compile_transition_input(
                left,
                TimelineClipEndpointContext::TransitionLeft {
                    transition_id: transition.transition_id,
                },
                source,
                timeline_frame,
                diagnostics,
                effects,
            )?;
            let right = compile_transition_input(
                right,
                TimelineClipEndpointContext::TransitionRight {
                    transition_id: transition.transition_id,
                },
                source,
                timeline_frame,
                diagnostics,
                effects,
            )?;
            let progress = transition.progress.normalized_f64().ok_or_else(|| {
                MondrianError::WorkflowStepFailed {
                    step_id: "compile_video_transition".to_owned(),
                    reason: format!(
                        "video Transition {} has invalid progress coordinates",
                        transition.transition_id
                    ),
                }
            })?;
            Ok(TimelineRenderPlanElement::CrossDissolve(Box::new(
                TimelineCrossDissolvePlan {
                    transition_id: transition.transition_id,
                    left,
                    right,
                    progress,
                },
            )))
        }
        FlatVideoTransitionDefinition::External { .. } => {
            Ok(TimelineRenderPlanElement::RegisteredTransition(Box::new(
                effects.registered_transition(
                    transition.transition_id,
                    sequence_time,
                    timeline_frame,
                )?,
            )))
        }
    }
}

#[cfg(test)]
fn validate_flat_transition_definition(transition: &FlatVideoTransition) -> Result<()> {
    match &transition.definition.definition {
        FlatVideoTransitionDefinition::CrossDissolve
            if transition.definition.properties.iter().next().is_none()
                && transition
                    .definition
                    .params
                    .as_object()
                    .is_some_and(|params| params.is_empty()) =>
        {
            Ok(())
        }
        FlatVideoTransitionDefinition::CrossDissolve => Err(MondrianError::WorkflowStepFailed {
            step_id: "compile_video_transition".to_owned(),
            reason: format!(
                "Cross Dissolve {} carries unsupported definition state",
                transition.transition_id
            ),
        }),
        FlatVideoTransitionDefinition::External { definition_id } => {
            Err(MondrianError::WorkflowStepFailed {
                step_id: "compile_video_transition".to_owned(),
                reason: format!(
                    "video Transition {} requires unavailable definition `{definition_id}`",
                    transition.transition_id
                ),
            })
        }
    }
}

fn compile_transition_input(
    clip: FlatActiveClip,
    endpoint: TimelineClipEndpointContext,
    source: &dyn RenderPlanSource,
    timeline_frame: i64,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineTransitionInputPlan> {
    if clip.is_disabled || clip.opacity.clamp(0.0, 1.0) <= 0.0 {
        return Ok(TimelineTransitionInputPlan::Transparent);
    }
    let element = compile_flat_clip(clip, endpoint, source, timeline_frame, diagnostics, effects)?
        .ok_or_else(|| MondrianError::WorkflowStepFailed {
            step_id: "compile_video_transition".to_owned(),
            reason: "Transition endpoint did not produce a visual input".to_owned(),
        })?;
    match element {
        TimelineRenderPlanElement::Media(media) => Ok(TimelineTransitionInputPlan::Media(media)),
        TimelineRenderPlanElement::SolidColor(solid) => {
            Ok(TimelineTransitionInputPlan::SolidColor(solid))
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            Ok(TimelineTransitionInputPlan::BasicTitle(title))
        }
        TimelineRenderPlanElement::NestedSequence(nested) => {
            Ok(TimelineTransitionInputPlan::NestedSequence(nested))
        }
        TimelineRenderPlanElement::Adjustment(_) => Err(MondrianError::WorkflowStepFailed {
            step_id: "compile_video_transition".to_owned(),
            reason: "Adjustment Layer cannot be a Transition endpoint".to_owned(),
        }),
        TimelineRenderPlanElement::CrossDissolve(_)
        | TimelineRenderPlanElement::RegisteredTransition(_) => {
            unreachable!("a Clip cannot lower itself")
        }
        TimelineRenderPlanElement::TimelineGrade(_) => {
            unreachable!("a Clip cannot lower itself into the Timeline Grade")
        }
    }
}

fn compile_flat_clip(
    ac: FlatActiveClip,
    endpoint: TimelineClipEndpointContext,
    source: &dyn RenderPlanSource,
    timeline_frame: i64,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Option<TimelineRenderPlanElement>> {
    let opacity = ac.opacity.clamp(0.0, 1.0);
    if ac.is_disabled || opacity <= 0.0 {
        diagnostics.skipped_zero_opacity += 1;
        return Ok(None);
    }
    lower_flat_clip(ac, endpoint, source, timeline_frame, opacity, effects).map(Some)
}

/// Compile the original Clip image while the source service is borrowed.
/// The caller takes only the picture and its Clip graph from this element.
pub(crate) fn evaluate_clip_image(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    sequence_time: TimelineTime,
    frame_seed: i64,
) -> Result<TimelineRenderPlanElement> {
    let schedule = program.schedule();
    let clip = schedule.clip_at_sequence_time(placement, sequence_time)?;
    lower_flat_clip(
        clip,
        placement.endpoint,
        schedule,
        frame_seed,
        1.0,
        &mut PreparedClipEffectResolver { program },
    )
}

fn lower_flat_clip(
    ac: FlatActiveClip,
    endpoint: TimelineClipEndpointContext,
    source: &dyn RenderPlanSource,
    timeline_frame: i64,
    opacity: f32,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineRenderPlanElement> {
    let effect_graph = effects.evaluate(&ac)?;
    let frame_seed = timeline_frame;
    let placement = TimelineClipExecutionRef {
        sequence_id: source.source_sequence_id(),
        sequence_revision: source.source_sequence_revision(),
        clip_id: ac.clip_id,
        clip_time: ac.clip_time,
        endpoint,
    };
    // This is an execution projection of the exact evaluated graph, not a
    // rewrite of the authoring source or its historical producer recipe.
    // Reuse the existing canvas staging path only when no reachable value can
    // observe it. Temporal source waves keep their producer-specific image
    // binding: current Source reachability is not proof about sampled times.
    // Adjustment keeps its distinct lower-stack blend semantics.
    if !matches!(&ac.content, ClipContent::AdjustmentLayer { .. })
        && !effects.requires_source_image(placement, &effect_graph)?
        && effect_graph.execution_envelope().aggregate().temporal_input
            == mondrian_effects::EffectTemporalInputExtent::CURRENT_FRAME
    {
        return Ok(TimelineRenderPlanElement::SolidColor(
            TimelineSolidColorPlan {
                placement,
                color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
            },
        ));
    }
    Ok(match ac.content {
        ClipContent::NestedSequence { sequence_id, color_processing } => {
            TimelineRenderPlanElement::NestedSequence(TimelineNestedSequencePlan {
                placement,
                sequence_id,
                source_sample: ac.source_sample,
                color_processing,
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
            })
        }
        ClipContent::AdjustmentLayer { .. } => {
            TimelineRenderPlanElement::Adjustment(TimelineAdjustmentPlan {
                placement,
                effect_graph,
                opacity,
                blend_policy: mondrian_core::EffectPassBlendPolicy::from_adjustment_mode(
                    ac.blend_mode,
                ),
                frame_seed,
            })
        }
        ClipContent::SolidColor { color, .. } => {
            TimelineRenderPlanElement::SolidColor(TimelineSolidColorPlan {
                placement,
                color,
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
            })
        }
        ClipContent::BasicTitle { title } => {
            let title = title.evaluate(ac.clip_time)?;
            TimelineRenderPlanElement::BasicTitle(TimelineBasicTitlePlan {
                placement,
                title,
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
            })
        }
        ClipContent::Media { asset_id, interpretation } => {
            let source_sample = interpretation.resolve_source_sample(ac.source_sample)?;
            TimelineRenderPlanElement::Media(TimelineMediaPlan {
                placement,
                asset_id,
                color_space_override: interpretation.color_space_override,
                pixel_aspect_ratio_override: interpretation.pixel_aspect_ratio_override,
                field_order_override: interpretation.field_order_override,
                alpha_interpretation: interpretation.alpha,
                frame_rate_override: interpretation.frame_rate_override,
                source_sample,
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
                auto_tone_map: source.auto_tone_map_media(),
            })
        }
    })
}

pub fn mat3_to_affine(cols: [f32; 9]) -> [f32; 6] {
    [cols[0], cols[3], cols[6], cols[1], cols[4], cols[7]]
}

/// Project an authoring-space affine transform into reduced-resolution render extents.
///
/// Timeline transforms map full-resolution source pixel coordinates into the
/// full-resolution sequence canvas. Preview samples and proxy frames may use
/// fewer pixels on either side of that mapping; those sampling-density changes
/// must not alter the authored spatial result.
pub fn project_affine_to_sampled_extents(
    transform: [f32; 6],
    source_authoring: mondrian_core::Resolution,
    source_sampled: mondrian_core::Resolution,
    output_authoring: mondrian_core::Resolution,
    output_sampled: mondrian_core::Resolution,
) -> Option<[f32; 6]> {
    if source_authoring.width == 0
        || source_authoring.height == 0
        || source_sampled.width == 0
        || source_sampled.height == 0
        || output_authoring.width == 0
        || output_authoring.height == 0
        || output_sampled.width == 0
        || output_sampled.height == 0
        || transform.iter().any(|value| !value.is_finite())
    {
        return None;
    }

    let source_x = source_authoring.width as f32 / source_sampled.width as f32;
    let source_y = source_authoring.height as f32 / source_sampled.height as f32;
    let output_x = output_sampled.width as f32 / output_authoring.width as f32;
    let output_y = output_sampled.height as f32 / output_authoring.height as f32;
    let projected = [
        output_x * transform[0] * source_x,
        output_x * transform[1] * source_y,
        output_x * transform[2],
        output_y * transform[3] * source_x,
        output_y * transform[4] * source_y,
        output_y * transform[5],
    ];
    projected.iter().all(|value| value.is_finite()).then_some(projected)
}

fn normalize_resolution_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    scale.clamp(0.125, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_core::types::{AssetId, Resolution};
    use mondrian_core::TimeScale;
    use mondrian_timeline::clip::{Clip, Transform2D};
    use mondrian_timeline::sequence::Sequence;
    use mondrian_timeline::track::Track;
    use mondrian_timeline::VideoTransition;

    fn tt(frame: i64, time_base: Rational) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, time_base))
            .expect("valid test time")
    }

    fn fp(frame: i64, time_base: Rational) -> FramePosition {
        FramePosition::new(frame, time_base)
    }

    fn analysis_elements(
        source: &dyn RenderPlanSource,
        timeline_frame: i64,
    ) -> Vec<TimelineRenderPlanElement> {
        evaluate_timeline_render_plan(
            source,
            TimelineEvaluationRequest::analysis(fp(timeline_frame, source.source_time_base())),
        )
        .expect("evaluate timeline")
        .elements
    }

    fn source_projection_fixture(
        content: ClipContent,
        effect: mondrian_core::effect_data::EffectNode,
    ) -> (Sequence, mondrian_core::ClipId) {
        let mut sequence = Sequence::new("Frozen source projection");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = Resolution { width: 3, height: 2 };
        sequence.settings.color.working_color_space =
            mondrian_core::WorkingColorSpace::LinearRec709;
        sequence.video_tracks.clear();
        let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        clip.content = content;
        clip.add_effect_node(effect);
        let id = clip.id;
        let mut track = Track::new_video("Original source");
        track.add_clip(clip).unwrap();
        sequence.video_tracks.push(track);
        (sequence, id)
    }

    #[test]
    fn source_free_clip_projection_keeps_original_media_title_and_nested_recipes() {
        let title = Clip::new_basic_title(
            "Unreachable glyphs",
            "Uninstalled font: no source pixels needed",
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .unwrap();
        let contents = [
            ClipContent::Media {
                asset_id: AssetId::new(),
                interpretation: Default::default(),
            },
            title.content,
            ClipContent::NestedSequence {
                sequence_id: mondrian_core::SequenceId::new(),
                color_processing: Default::default(),
            },
        ];
        for (index, content) in contents.into_iter().enumerate() {
            let (effect, calls) =
                crate::timeline_composite::source_materialization_tests::source_node();
            let (sequence, id) = source_projection_fixture(content, effect);
            let program = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
            let plan = evaluate_prepared_visual_program(
                &program,
                TimelineEvaluationRequest::preview(fp(0, sequence.time_base()), 1.),
            )
            .unwrap();
            let [TimelineRenderPlanElement::SolidColor(staging)] = plan.elements.as_slice() else {
                panic!("source-free execution needs no raw producer");
            };
            assert!(!staging.effect_graph.requires_source_image());
            assert_eq!(staging.placement.clip_id, id);
            assert_eq!(staging.color, Color { r: 0., g: 0., b: 0., a: 0. });
            assert_eq!(
                program.materialization_contract().author_resolution(),
                sequence.settings.resolution
            );
            // Range capture and historical requests retain the original recipe;
            // current pixel reachability is not permission to delete sources.
            let declared = program
                .preflight_range_dependencies(TimelineTime::ZERO, TimelineTime::ZERO)
                .unwrap();
            assert_eq!(declared.media_asset_ids.len(), usize::from(index == 0));
            assert_eq!(
                declared.basic_title_font_queries.len(),
                usize::from(index == 1)
            );
            assert_eq!(declared.nested_demands.len(), usize::from(index == 2));
            calls.assert_untouched();
        }
    }

    #[test]
    fn disabled_noimage_factory_never_substitutes_clear_for_a_reachable_title() {
        let mut effect = crate::timeline_composite::source_materialization_tests::source_node().0;
        effect.is_enabled = false;
        let content = Clip::new_basic_title(
            "Reachable glyphs",
            "Uninstalled font: original source must still fail",
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .unwrap()
        .content;
        let (sequence, id) = source_projection_fixture(content, effect);
        let program = crate::PreparedVisualProgram::prepare(&sequence).unwrap();
        let plan = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::preview(fp(0, sequence.time_base()), 1.),
        )
        .unwrap();
        let [TimelineRenderPlanElement::BasicTitle(title)] = plan.elements.as_slice() else {
            panic!("a reachable title must retain its real producer");
        };
        assert_eq!(title.placement.clip_id, id);
        assert!(title.effect_graph.requires_source_image());
    }

    #[test]
    fn source_free_current_graph_keeps_temporal_title_source_wave_binding() {
        use mondrian_effects::{
            instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
            EffectDefinition, EffectExecutionContract, EffectExecutionModes, EffectRenderOp,
            EffectRoiPropagation, EffectTemporalInputExtent, EffectTemporalSpan,
        };
        let (effect, calls) =
            crate::timeline_composite::source_materialization_tests::source_node_when(|time| {
                time >= TimelineTime::ZERO
            });
        let content = Clip::new_basic_title(
            "Original temporal recipe",
            "Uninstalled font: producer metadata binds after source discovery",
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .unwrap()
        .content;
        let (mut sequence, id) = source_projection_fixture(content, effect);
        let key = format!(
            "test.source-projection.temporal.{}",
            mondrian_core::EffectId::new()
        );
        let offset = TimelineTime::new(-1, 4).unwrap();
        register_effect_definition(
            EffectDefinition::new(
                &key,
                "Original finite input",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(TimelineTime::new(1, 4).unwrap()),
                    future: EffectTemporalSpan::None,
                },
                roi_propagation: EffectRoiPropagation::PixelLocal,
                ..EffectExecutionContract::IDENTITY
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: offset,
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .unwrap();
        sequence.video_tracks[0].clips[0].add_effect_node(
            instantiate_effect_node(mondrian_core::effect_data::EffectType::External(key)).unwrap(),
        );
        let program = Arc::new(crate::PreparedVisualProgram::prepare(&sequence).unwrap());
        let request = TimelineEvaluationRequest::export(fp(0, sequence.time_base()));
        let plan = evaluate_prepared_visual_program(&program, request).unwrap();
        let [TimelineRenderPlanElement::BasicTitle(title)] = plan.elements.as_slice() else {
            panic!("the temporal planner still needs its original producer domain");
        };
        assert_eq!(title.placement.clip_id, id);
        assert!(
            !title.effect_graph.requires_source_image(),
            "only the current graph is source-free"
        );
        let extent = mondrian_effects::EffectFrameExtent::new(
            sequence.settings.resolution.width,
            sequence.settings.resolution.height,
        );
        let owner = crate::TimelineFrameExecutionRequest::new(
            request,
            1,
            mondrian_effects::EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            mondrian_core::ExecutionCancellationToken::new(),
        );
        let frozen = crate::TimelineCompositeScratch::default()
            .prepare_timeline_frame_execution(&program, owner)
            .unwrap();
        assert_eq!(frozen.temporal_title_inputs().len(), 1);
        assert_eq!(
            frozen.temporal_title_inputs()[0]
                .source_samples()
                .map(|(time, _)| time)
                .collect::<Vec<_>>(),
            [offset],
            "the sampled graph bypasses NoImage and still needs its real title producer",
        );
        assert_eq!(
            calls.process_count(),
            0,
            "source discovery cannot run generator DSP"
        );
    }

    #[test]
    fn evaluation_request_preview_carries_interactive_contract() {
        let position = fp(42, Rational::new(1, 24));
        let request = TimelineEvaluationRequest::preview(position, 0.5);

        assert_eq!(request.position, position);
        assert_eq!(request.intent, TimelineRenderIntent::Preview);
        assert_eq!(request.settings.quality, TimelineRenderQuality::Interactive);
        assert_eq!(
            request.settings.color_target,
            TimelineRenderColorTarget::Display
        );
        assert!(request.settings.allow_frame_drop);
        assert_eq!(request.settings.resolution_scale, 0.5);
    }

    #[test]
    fn evaluation_request_export_disallows_frame_drop() {
        let request = TimelineEvaluationRequest::export(fp(12, Rational::new(1001, 30_000)));

        assert_eq!(request.intent, TimelineRenderIntent::Export);
        assert_eq!(request.settings.quality, TimelineRenderQuality::Final);
        assert_eq!(
            request.settings.color_target,
            TimelineRenderColorTarget::Export
        );
        assert!(!request.settings.allow_frame_drop);
        assert_eq!(request.settings.resolution_scale, 1.0);
    }

    #[test]
    fn evaluation_rejects_a_position_on_a_different_grid() {
        let sequence = Sequence::new("wrong evaluation grid");
        let equivalent_but_not_identical =
            Rational::new(sequence.time_base().num * 2, sequence.time_base().den * 2);

        let error = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::analysis(fp(0, equivalent_but_not_identical)),
        )
        .expect_err("the request grid must match exactly");

        assert!(error.to_string().contains("does not match"));
    }

    #[test]
    fn evaluation_rejects_a_negative_frame_instead_of_clamping_it() {
        let sequence = Sequence::new("negative evaluation position");

        let error = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::analysis(fp(-1, sequence.time_base())),
        )
        .expect_err("negative evaluation must fail closed");

        assert!(error.to_string().contains("negative"));
    }

    #[test]
    fn sampled_extent_projection_preserves_authored_fit_across_preview_and_proxy_sizes() {
        let source_authoring = Resolution { width: 3840, height: 2160 };
        let output_authoring = Resolution { width: 1920, height: 1080 };
        let cases = [
            (
                Resolution { width: 3840, height: 2160 },
                Resolution { width: 1920, height: 1080 },
            ),
            (
                Resolution { width: 1920, height: 1080 },
                Resolution { width: 960, height: 540 },
            ),
            (
                Resolution { width: 1280, height: 720 },
                Resolution { width: 480, height: 270 },
            ),
            (
                Resolution { width: 960, height: 540 },
                Resolution { width: 480, height: 270 },
            ),
        ];

        for (source_sampled, output_sampled) in cases {
            let projected = project_affine_to_sampled_extents(
                [0.5, 0.0, 0.0, 0.0, 0.5, 0.0],
                source_authoring,
                source_sampled,
                output_authoring,
                output_sampled,
            )
            .expect("valid sampled extents");

            let bottom_right = glam::Vec2::new(
                projected[0] * source_sampled.width as f32
                    + projected[1] * source_sampled.height as f32
                    + projected[2],
                projected[3] * source_sampled.width as f32
                    + projected[4] * source_sampled.height as f32
                    + projected[5],
            );
            assert!((bottom_right.x - output_sampled.width as f32).abs() < 0.01);
            assert!((bottom_right.y - output_sampled.height as f32).abs() < 0.01);
        }
    }

    #[test]
    fn sampled_extent_projection_scales_axes_and_translation_independently() {
        let projected = project_affine_to_sampled_extents(
            [0.0, -1.0, 120.0, 1.0, 0.0, 80.0],
            Resolution { width: 4000, height: 2000 },
            Resolution { width: 1000, height: 1000 },
            Resolution { width: 2000, height: 1000 },
            Resolution { width: 1000, height: 250 },
        )
        .expect("valid sampled extents");

        assert_eq!(projected, [0.0, -1.0, 60.0, 1.0, 0.0, 20.0]);
    }

    #[test]
    fn render_plan_uses_track_blend_mode_for_media_and_adjustment() {
        let mut seq = Sequence::new("render-plan-blend");
        let tb = seq.time_base();
        seq.settings.resolution = Resolution::FHD;
        seq.video_tracks[0].blend_mode = BlendMode::Screen;
        seq.video_tracks[1].blend_mode = BlendMode::Multiply;

        let media = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        let adjustment = Clip::new_adjustment_layer(AssetId::new(), tt(0, tb), tt(20, tb))
            .expect("valid adjustment clip");
        seq.video_tracks[0].add_clip(media).expect("add media");
        seq.video_tracks[1].add_clip(adjustment).expect("add adjustment");

        let plan = analysis_elements(&seq, 5);
        assert_eq!(plan.len(), 2);

        match &plan[0] {
            TimelineRenderPlanElement::Media(media) => {
                assert_eq!(media.blend_mode, BlendMode::Screen);
            }
            _ => panic!("expected media"),
        }

        match &plan[1] {
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                assert_eq!(
                    adjustment.blend_policy,
                    mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Multiply)
                );
            }
            _ => panic!("expected adjustment"),
        }
    }

    #[test]
    fn render_plan_prefers_clip_blend_mode_over_track() {
        let mut seq = Sequence::new("render-plan-clip-override");
        let tb = seq.time_base();
        seq.video_tracks[0].blend_mode = BlendMode::Screen;

        let mut media = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        media.blend_mode = Some(BlendMode::HardLight);
        seq.video_tracks[0].add_clip(media).expect("add media");

        let plan = analysis_elements(&seq, 5);
        assert_eq!(plan.len(), 1);
        match &plan[0] {
            TimelineRenderPlanElement::Media(media) => {
                assert_eq!(media.blend_mode, BlendMode::HardLight);
            }
            _ => panic!("expected media"),
        }
    }

    #[test]
    fn render_plan_evaluates_transform_and_title_in_one_clip_local_domain() {
        let mut seq = Sequence::new("clip-local-render-plan");
        let tb = seq.time_base();
        let mut title = Clip::new_basic_title("Mondrian", "Segoe UI", tt(10, tb), tt(20, tb))
            .expect("valid Basic Title");
        title.set_source_origin(tt(100, tb)).expect("set source origin");
        for (time, opacity, font_size) in [(tt(0, tb), 0.0, 40.0), (tt(20, tb), 1.0, 80.0)] {
            title
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(opacity)),
                })
                .expect("opacity key");
            title
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: mondrian_core::BasicTitle::FONT_SIZE_PATH.to_owned(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(font_size)),
                })
                .expect("font-size key");
        }
        seq.video_tracks[0].add_clip(title).expect("add title");

        let preview = evaluate_timeline_render_plan(
            &seq,
            TimelineEvaluationRequest::preview(fp(20, tb), 0.5),
        )
        .expect("preview plan");
        let export =
            evaluate_timeline_render_plan(&seq, TimelineEvaluationRequest::export(fp(20, tb)))
                .expect("export plan");
        assert_eq!(
            preview_semantic_signature(&preview),
            preview_semantic_signature(&export)
        );

        let TimelineRenderPlanElement::BasicTitle(title) = &preview.elements[0] else {
            panic!("expected Basic Title");
        };

        assert!((title.opacity - 0.5).abs() < 1.0e-6);
        assert!((title.title.font_size - 60.0).abs() < 1.0e-5);
    }

    #[test]
    fn render_plan_carries_clip_media_interpretation() {
        let mut seq = Sequence::new("render-plan-interpretation");
        let tb = seq.time_base();
        let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        let interpretation = clip.media_interpretation_mut().expect("media interpretation");
        interpretation.color_space_override = Some(mondrian_core::types::ColorSpace::Srgb);
        interpretation.pixel_aspect_ratio_override = Some(PixelAspectRatio::Anamorphic2x);
        interpretation.field_order_override = Some(FieldOrder::Progressive);
        interpretation.alpha = AlphaInterpretation::Premultiplied;
        seq.video_tracks[0].add_clip(clip).expect("add clip");

        let plan = analysis_elements(&seq, 0);
        let TimelineRenderPlanElement::Media(media) = &plan[0] else {
            panic!("expected media plan");
        };
        assert_eq!(
            media.color_space_override,
            Some(mondrian_core::types::ColorSpace::Srgb)
        );
        assert_eq!(
            media.pixel_aspect_ratio_override,
            Some(PixelAspectRatio::Anamorphic2x)
        );
        assert_eq!(media.field_order_override, Some(FieldOrder::Progressive));
        assert_eq!(
            media.alpha_interpretation,
            AlphaInterpretation::Premultiplied
        );
        assert_eq!(media.transform, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    }

    #[test]
    fn render_plan_resolves_exact_source_time_on_overridden_frame_grid() {
        let mut seq = Sequence::new("render-plan-frame-rate-override");
        let tb = seq.time_base();
        let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
        clip.media_interpretation_mut()
            .expect("media interpretation")
            .frame_rate_override = Some(Rational::FPS_30);
        seq.video_tracks[0].add_clip(clip).expect("add clip");

        let plan = analysis_elements(&seq, 15);
        let TimelineRenderPlanElement::Media(media) = &plan[0] else {
            panic!("expected media plan");
        };
        assert_eq!(
            media.source_sample,
            mondrian_core::SourceSampleTarget::covering(
                TimelineTime::new(3, 5).expect("exact source time"),
            )
        );
    }

    #[test]
    fn render_plan_preserves_exact_source_time_without_an_override_grid() {
        let mut seq = Sequence::new("render-plan-native-source-time");
        let tb = seq.time_base();
        let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(30, tb)).expect("valid clip");
        clip.set_source_origin(TimelineTime::new(1, 7).expect("exact source offset"))
            .expect("set source origin");
        seq.video_tracks[0].add_clip(clip).expect("add clip");

        let plan = analysis_elements(&seq, 15);
        let TimelineRenderPlanElement::Media(media) = &plan[0] else {
            panic!("expected media plan");
        };
        assert_eq!(
            media.source_sample,
            mondrian_core::SourceSampleTarget::covering(
                TimelineTime::new(26, 35).expect("exact source time"),
            )
        );
    }

    #[test]
    fn reverse_render_plan_preserves_strict_predecessor_until_decode_grid() {
        let mut sequence = Sequence::new("reverse render plan");
        let time_base = sequence.time_base();
        let mut clip =
            Clip::new(AssetId::new(), tt(0, time_base), tt(20, time_base)).expect("valid Clip");
        clip.set_constant_source_time_map(
            TimelineTime::new(1, 1).expect("exclusive reverse origin"),
            TimeScale::NEGATIVE_ONE,
        )
        .expect("reverse map");
        sequence.video_tracks[0].add_clip(clip).expect("add Clip");

        let plan = analysis_elements(&sequence, 0);
        let TimelineRenderPlanElement::Media(media) = &plan[0] else {
            panic!("expected media plan");
        };
        assert_eq!(
            media.source_sample,
            mondrian_core::SourceSampleTarget::strict_predecessor(
                TimelineTime::new(1, 1).expect("exclusive reverse origin"),
            )
        );
    }

    #[test]
    fn color_diagnostics_expose_media_interpretation_and_sequence_output() {
        let mut seq = Sequence::new("color-diagnostics");
        let tb = seq.time_base();
        seq.settings.color.working_color_space = mondrian_core::WorkingColorSpace::LinearRec2020;
        seq.settings.color.program_output.color_space = ColorSpace::Rec2100Pq;
        let mut clip = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        let asset_id = clip.media_asset_id().expect("media asset");
        let interpretation = clip.media_interpretation_mut().expect("media interpretation");
        interpretation.color_space_override = Some(ColorSpace::AppleLogBt2020);
        interpretation.pixel_aspect_ratio_override = Some(PixelAspectRatio::DvcproHd);
        interpretation.field_order_override = Some(FieldOrder::LowerFirst);
        interpretation.alpha = AlphaInterpretation::Ignore;
        seq.video_tracks[0].add_clip(clip).expect("add clip");

        let diagnostics = collect_timeline_color_diagnostics(
            &seq,
            4,
            seq.settings.color.working_color_space,
            seq.settings.color.program_output.color_space,
        )
        .expect("collect diagnostics");
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.asset_id, asset_id);
        assert_eq!(
            diagnostic.input_color_space_override,
            Some(ColorSpace::AppleLogBt2020)
        );
        assert_eq!(
            diagnostic.working_color_space,
            WorkingColorSpace::LinearRec2020
        );
        assert_eq!(diagnostic.output_color_space, ColorSpace::Rec2100Pq);
        assert_eq!(
            diagnostic.output_encoding.kind,
            mondrian_core::ColorEncodingKind::DisplayHdr
        );
        assert_eq!(
            diagnostic
                .input_encoding_override
                .expect("clip override should carry encoding")
                .kind,
            mondrian_core::ColorEncodingKind::SceneLog
        );
        assert_eq!(
            diagnostic.pixel_aspect_ratio_override,
            Some(PixelAspectRatio::DvcproHd)
        );
        assert_eq!(
            diagnostic.field_order_override,
            Some(FieldOrder::LowerFirst)
        );
        assert_eq!(diagnostic.alpha_interpretation, AlphaInterpretation::Ignore);
    }

    #[test]
    fn color_diagnostics_can_carry_display_view_context() {
        let mut seq = Sequence::new("display-view-diagnostics");
        let tb = seq.time_base();
        let clip = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        seq.video_tracks[0].add_clip(clip).expect("add clip");

        let diagnostics = collect_timeline_color_diagnostics_with_display_view(
            &seq,
            4,
            WorkingColorSpace::LinearRec709,
            ColorSpace::Srgb,
            Some("sRGB - Display"),
            Some("ACES 2.0 - SDR 100 nits (Rec.709)"),
        )
        .expect("collect diagnostics");

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].ocio_display.as_deref(),
            Some("sRGB - Display")
        );
        assert_eq!(
            diagnostics[0].ocio_view.as_deref(),
            Some("ACES 2.0 - SDR 100 nits (Rec.709)")
        );
    }

    #[test]
    fn render_plan_carries_nested_clip_color_processing() {
        let mut seq = Sequence::new("render-plan-nested-processing");
        let tb = seq.time_base();
        let child = Sequence::new("child");
        let child_id = child.id;
        let mut nested_clip =
            Clip::new_nested_sequence(child_id, tt(0, tb), tt(20, tb), Some("child".to_string()))
                .expect("valid nested clip");
        let ClipContent::NestedSequence { color_processing, .. } = &mut nested_clip.content else {
            panic!("expected nested Clip content");
        };
        *color_processing = NestedColorProcessing::ForceParentWorkingSpace;

        seq.video_tracks[0].add_clip(nested_clip).expect("add nested sequence");

        let plan = analysis_elements(&seq, 0);
        let TimelineRenderPlanElement::NestedSequence(nested) = &plan[0] else {
            panic!("expected nested sequence plan");
        };
        assert_eq!(
            nested.color_processing,
            NestedColorProcessing::ForceParentWorkingSpace
        );
    }

    #[test]
    fn preview_and_export_requests_preserve_timeline_semantics() {
        let mut seq = Sequence::new("preview-export-contract");
        seq.video_tracks = vec![
            Track::new_video("V1"),
            Track::new_video("V2"),
            Track::new_video("V3"),
            Track::new_video("V4"),
        ]
        .into();
        seq.video_tracks[1].blend_mode = BlendMode::Screen;
        seq.video_tracks[3].blend_mode = BlendMode::Multiply;
        let tb = seq.time_base();

        let media_asset = AssetId::new();
        let mut media = Clip::new(media_asset, tt(0, tb), tt(30, tb)).expect("valid clip");
        media.set_source_origin(tt(3, tb)).expect("set source origin");
        let interpretation = media.media_interpretation_mut().expect("media interpretation");
        interpretation.color_space_override = Some(ColorSpace::Srgb);
        interpretation.pixel_aspect_ratio_override = Some(PixelAspectRatio::Anamorphic2x);
        interpretation.field_order_override = Some(FieldOrder::UpperFirst);
        interpretation.alpha = AlphaInterpretation::Premultiplied;
        media.blend_mode = Some(BlendMode::HardLight);
        seq.video_tracks[0].add_clip(media).expect("add media");

        let solid = Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(16, 48, 128, 255),
            tt(0, tb),
            tt(30, tb),
        )
        .expect("valid solid clip");
        seq.video_tracks[1].add_clip(solid).expect("add solid");

        let child_id = SequenceId::new();
        let mut nested =
            Clip::new_nested_sequence(child_id, tt(5, tb), tt(30, tb), Some("child".to_owned()))
                .expect("valid nested clip");
        nested.set_source_origin(tt(20, tb)).expect("set source origin");
        let ClipContent::NestedSequence { color_processing, .. } = &mut nested.content else {
            panic!("expected nested Clip content");
        };
        *color_processing = NestedColorProcessing::ForceParentWorkingSpace;
        seq.video_tracks[2].add_clip(nested).expect("add nested");

        let adjustment = Clip::new_adjustment_layer(AssetId::new(), tt(0, tb), tt(30, tb))
            .expect("valid adjustment clip");
        seq.video_tracks[3].add_clip(adjustment).expect("add adjustment");

        let preview = evaluate_timeline_render_plan(
            &seq,
            TimelineEvaluationRequest::preview(fp(12, tb), 0.25),
        )
        .expect("preview plan");
        let export =
            evaluate_timeline_render_plan(&seq, TimelineEvaluationRequest::export(fp(12, tb)))
                .expect("export plan");

        assert_eq!(preview.position, export.position);
        assert_ne!(preview.intent, export.intent);
        assert_ne!(preview.settings, export.settings);
        assert_eq!(preview.diagnostics, export.diagnostics);
        assert_eq!(preview.len(), 4);
        assert_eq!(
            preview_semantic_signature(&preview),
            preview_semantic_signature(&export)
        );
    }

    #[test]
    fn evaluate_timeline_render_plan_reports_filtering_diagnostics() {
        let mut seq = Sequence::new("render-plan-diagnostics");
        let tb = seq.time_base();
        let mut hidden = Clip::new(AssetId::new(), tt(0, tb), tt(20, tb)).expect("valid clip");
        hidden
            .transform
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: Transform2D::OPACITY_PATH.to_string(),
                value: PropertyValue::Float(0.0),
            })
            .expect("set clip opacity");
        seq.video_tracks[0].add_clip(hidden).expect("add hidden");

        let visible = Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(255, 0, 0, 255),
            tt(0, tb),
            tt(20, tb),
        )
        .expect("valid solid clip");
        seq.video_tracks[1].add_clip(visible).expect("add visible");

        let plan =
            evaluate_timeline_render_plan(&seq, TimelineEvaluationRequest::preview(fp(4, tb), 0.5))
                .expect("preview plan");

        assert_eq!(plan.position, fp(4, tb));
        assert_eq!(plan.intent, TimelineRenderIntent::Preview);
        assert_eq!(plan.diagnostics.active_visual_items, 2);
        assert_eq!(plan.diagnostics.emitted_elements, 1);
        assert_eq!(plan.diagnostics.skipped_zero_opacity, 1);
        assert_eq!(plan.len(), 1);
    }

    #[test]
    fn prepared_transition_progress_preserves_double_precision_for_adapters() {
        let mut sequence = Sequence::new("transition Double projection");
        let time_base = sequence.time_base();
        let mut left =
            Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("left");
        left.set_source_origin(tt(5, time_base)).expect("left source");
        let mut right =
            Clip::new(AssetId::new(), tt(10, time_base), tt(10, time_base)).expect("right");
        right.set_source_origin(tt(20, time_base)).expect("right source");
        let endpoints = (left.id, right.id);
        sequence.video_tracks[0].add_clip(left).expect("left placement");
        sequence.video_tracks[0].add_clip(right).expect("right placement");
        let duration = 7;
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            endpoints.0,
            endpoints.1,
            mondrian_core::TimelineTimeRange::new(tt(8, time_base), tt(duration, time_base))
                .expect("transition range"),
        ));
        let program = PreparedVisualProgram::prepare(&sequence).expect("prepared owner");
        let mut session = EffectExecutionSession::default();
        for elapsed in [1, 2, 4, 6] {
            let expected = elapsed as f64 / duration as f64;
            assert_ne!(
                expected,
                f64::from(expected as f32),
                "fixture separates Double from Float"
            );
            let position = fp(8 + elapsed, time_base);
            for request in [
                TimelineEvaluationRequest::preview(position, 0.5),
                TimelineEvaluationRequest::export(position),
            ] {
                for plan in [
                    evaluate_prepared_visual_program(&program, request).expect("scalar plan"),
                    evaluate_prepared_visual_program_with_session(&program, request, &mut session)
                        .expect("session plan"),
                ] {
                    let [TimelineRenderPlanElement::CrossDissolve(transition)] =
                        plan.elements.as_slice()
                    else {
                        panic!("one Transition replaces both endpoints");
                    };
                    let actual = transition.progress;
                    assert!(
                        (actual - expected).abs() <= 4.0 * f64::EPSILON * expected,
                        "adapter progress must retain Double precision: {actual} versus {expected}"
                    );
                }
            }
        }
    }

    fn prepared_endpoint_fixture() -> (
        Sequence,
        PreparedVisualProgram,
        TimelineClipExecutionRef,
        TimelineClipExecutionRef,
    ) {
        let mut sequence = Sequence::new("prepared endpoint input");
        let tb = sequence.time_base();
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        track.blend_mode = BlendMode::Screen;
        track
            .opacity
            .set_static_value(PropertyValue::Float(0.5))
            .expect("Track opacity");
        let mut left = Clip::new(AssetId::new(), tt(10, tb), tt(10, tb)).expect("left");
        left.clip_time_in = tt(3, tb);
        left.set_constant_source_time_map(tt(100, tb), TimeScale::new(3, 2).expect("forward"))
            .expect("left source map");
        left.transform.set_position(glam::Vec2::new(7.0, -3.0));
        for (time, value) in [(tt(3, tb), 0.25), (tt(13, tb), 0.75)] {
            left.transform
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(value)),
                })
                .expect("Clip opacity");
        }
        left.add_effect_node(
            mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::GaussianBlur)
                .expect("registered effect with canonical parameter schema"),
        );
        let mut right = Clip::new(AssetId::new(), tt(20, tb), tt(10, tb)).expect("right");
        right.clip_time_in = tt(11, tb);
        right
            .set_constant_source_time_map(tt(300, tb), TimeScale::new(-1, 2).expect("reverse"))
            .expect("right source map");
        let third = Clip::new(AssetId::new(), tt(30, tb), tt(10, tb)).expect("third");
        let (a, b, c) = (left.id, right.id, third.id);
        let current_clip_time =
            left.timeline_to_clip_time(tt(19, tb)).expect("current author time");
        let right_clip_time = right.timeline_to_clip_time(tt(19, tb)).expect("current right time");
        track.add_clip(left).expect("place left");
        track.add_clip(right).expect("place right");
        track.add_clip(third).expect("place third");
        sequence.video_tracks.push(track);
        for (left, right, start) in [(a, b, 18), (b, c, 28)] {
            sequence.video_transitions.push(VideoTransition::cross_dissolve(
                left,
                right,
                mondrian_core::TimelineTimeRange::new(tt(start, tb), tt(4, tb))
                    .expect("Transition"),
            ));
        }
        let id = sequence.video_transitions[0].id;
        let left_ref = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: a,
            clip_time: current_clip_time,
            endpoint: TimelineClipEndpointContext::TransitionLeft { transition_id: id },
        };
        let right_ref = TimelineClipExecutionRef {
            clip_id: b,
            clip_time: right_clip_time,
            endpoint: TimelineClipEndpointContext::TransitionRight { transition_id: id },
            ..left_ref
        };
        let program = PreparedVisualProgram::prepare(&sequence).expect("prepared owner");
        (sequence, program, left_ref, right_ref)
    }

    #[test]
    fn prepared_transition_endpoint_uses_original_side_time_and_frozen_processing() {
        let (mut sequence, program, left_ref, right_ref) = prepared_endpoint_fixture();
        let tb = sequence.time_base();
        let mut session = EffectExecutionSession::default();
        let endpoint =
            evaluate_prepared_transition_endpoint(&program, left_ref, tt(16, tb), tb, &mut session)
                .expect("historical left before consumer");
        let TimelineTransitionInputPlan::Media(left) = endpoint else {
            panic!("media endpoint");
        };
        let scalar =
            evaluate_timeline_render_plan(&sequence, TimelineEvaluationRequest::export(fp(16, tb)))
                .expect("independent scalar frame");
        let [TimelineRenderPlanElement::Media(expected)] = scalar.elements.as_slice() else {
            panic!("sole left");
        };
        assert_eq!(
            left.source_sample,
            mondrian_core::SourceSampleTarget::covering(tt(109, tb))
        );
        assert_eq!(left.placement.clip_time, tt(9, tb));
        assert_eq!(left.placement.endpoint, left_ref.endpoint);
        assert_eq!(left.opacity, expected.opacity);
        assert_eq!(left.transform, expected.transform);
        assert_eq!(left.blend_mode, expected.blend_mode);
        assert_eq!(left.frame_seed, 16);
        assert_eq!(
            left.effect_graph.signature_hash(),
            expected.effect_graph.signature_hash()
        );
        // A different Transition is now active. The captured input keeps A's
        // original endpoints, including hidden handles after the left out-edge.
        let active = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::export(fp(28, tb)),
        )
        .expect("later frame");
        assert!(
            matches!(active.elements.as_slice(), [TimelineRenderPlanElement::CrossDissolve(t)]
            if t.transition_id == sequence.video_transitions[1].id)
        );
        for (reference, source, clip_time) in [(left_ref, 127, 21), (right_ref, 296, 19)] {
            let plan = evaluate_prepared_transition_endpoint(
                &program,
                reference,
                tt(28, tb),
                tb,
                &mut session,
            )
            .expect("captured endpoint");
            let TimelineTransitionInputPlan::Media(input) = plan else {
                panic!("media endpoint");
            };
            assert_eq!(input.placement.clip_id, reference.clip_id);
            assert_eq!(input.placement.endpoint, reference.endpoint);
            assert_eq!(input.placement.clip_time, tt(clip_time, tb));
            assert_eq!(input.source_sample.time(), tt(source, tb));
            assert_eq!(input.frame_seed, 28);
            if reference == right_ref {
                assert_eq!(
                    input.source_sample,
                    mondrian_core::SourceSampleTarget::strict_predecessor(tt(source, tb))
                );
            }
        }
        sequence.video_tracks[0].clips[0]
            .transform
            .set_position(glam::Vec2::splat(999.0));
        sequence.video_tracks[0].clips[0]
            .set_source_origin(tt(900, tb))
            .expect("live edit");
        let retained =
            evaluate_prepared_transition_endpoint(&program, left_ref, tt(16, tb), tb, &mut session)
                .expect("frozen endpoint");
        let TimelineTransitionInputPlan::Media(retained) = retained else {
            panic!("media endpoint");
        };
        assert_eq!(retained.source_sample, left.source_sample);
        assert_eq!(retained.transform, left.transform);
        assert_eq!(
            retained.effect_graph.signature_hash(),
            left.effect_graph.signature_hash()
        );
    }

    #[test]
    fn prepared_transition_endpoint_preserves_caller_field_grid() {
        let (sequence, program, left, _) = prepared_endpoint_fixture();
        let tb = sequence.time_base();
        let field_grid = Rational::new(tb.num, tb.den.checked_mul(2).expect("field grid"));
        let field_position = fp(32, field_grid);
        let time = TimelineTime::from_frame_position(field_position).expect("field time");
        assert_eq!(time, tt(16, tb));
        let whole = evaluate_prepared_visual_program(
            &program,
            TimelineEvaluationRequest::export(field_position),
        )
        .expect("field render plan");
        let [TimelineRenderPlanElement::Media(expected)] = whole.elements.as_slice() else {
            panic!("sole left");
        };
        let endpoint = evaluate_prepared_transition_endpoint(
            &program,
            left,
            time,
            field_grid,
            &mut EffectExecutionSession::default(),
        )
        .expect("field endpoint");
        let TimelineTransitionInputPlan::Media(input) = endpoint else {
            panic!("media endpoint");
        };
        assert_eq!(input.source_sample, expected.source_sample);
        assert_eq!(
            input.frame_seed, expected.frame_seed,
            "endpoint must retain caller field grid"
        );
        let mut session = EffectExecutionSession::default();
        let invalid_grid = Rational::new(tb.num, tb.den.checked_mul(3).expect("other grid"));
        assert!(evaluate_prepared_transition_endpoint(
            &program,
            left,
            time,
            invalid_grid,
            &mut session
        )
        .is_err());
        let historical = evaluate_prepared_transition_endpoint(
            &program,
            left,
            tt(-1, field_grid),
            field_grid,
            &mut session,
        )
        .expect("negative requested time is legal");
        let TimelineTransitionInputPlan::Media(historical) = historical else {
            panic!("historical media endpoint");
        };
        assert_eq!(historical.frame_seed, -1);
    }

    #[test]
    fn prepared_transition_endpoint_refuses_stale_side_and_unavailable_parent() {
        let (mut sequence, program, left, right) = prepared_endpoint_fixture();
        let tb = sequence.time_base();
        let time = tt(19, tb);
        let mut session = EffectExecutionSession::default();
        for invalid in [
            TimelineClipExecutionRef {
                endpoint: TimelineClipEndpointContext::Ordinary,
                ..left
            },
            TimelineClipExecutionRef { sequence_id: SequenceId::new(), ..left },
            TimelineClipExecutionRef {
                sequence_revision: sequence.revision.checked_next().expect("revision"),
                ..left
            },
            TimelineClipExecutionRef { endpoint: right.endpoint, ..left },
        ] {
            assert!(evaluate_prepared_transition_endpoint(
                &program,
                invalid,
                time,
                tb,
                &mut session
            )
            .is_err());
        }
        sequence.video_tracks[0].clips[0].is_disabled = true;
        sequence.video_transitions[0].transition_type =
            mondrian_timeline::VideoTransitionType::External {
                definition_id: "missing.transition".to_owned(),
            };
        let blocked =
            PreparedVisualProgram::prepare(&sequence).expect("recoverable unavailable parent");
        let error = evaluate_prepared_transition_endpoint(&blocked, left, time, tb, &mut session)
            .expect_err("disabled input must not bypass unavailable parent");
        assert!(error.to_string().contains("missing.transition"));
    }

    fn complete_transition_input_fixture(
    ) -> (Sequence, TimelineClipExecutionRef, TimelineClipExecutionRef) {
        let mut sequence = Sequence::new("complete Transition input");
        sequence.settings.frame_rate = Rational::FPS_24;
        sequence.settings.resolution = Resolution { width: 2, height: 1 };
        let tb = sequence.time_base();
        sequence.video_tracks.clear();
        let correction = || {
            let kind = mondrian_effects::EffectType::BasicCorrection;
            let mut node = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
            node.set_static_value_by_parameter(
                &kind.parameter_id("exposure").unwrap(),
                PropertyValue::Float(0.5),
            )
            .unwrap();
            node
        };
        for label in ["backdrop", "Adjustment", "consumer", "excluded upper"] {
            let mut track = Track::new_video(label);
            if label == "Adjustment" {
                let mut clip =
                    Clip::new_adjustment_layer(AssetId::new(), tt(0, tb), tt(60, tb)).unwrap();
                clip.add_effect_node(correction());
                track.add_clip(clip).unwrap();
            } else {
                for start in if label == "consumer" {
                    vec![10, 20, 30]
                } else {
                    vec![0]
                } {
                    let mut clip = Clip::new_solid_color(
                        AssetId::new(),
                        if label == "backdrop" {
                            Color { r: 0.1, g: 0.3, b: 0.5, a: 0.4 }
                        } else {
                            Color { r: 0.7, g: 0.2, b: 0.1, a: 0.6 }
                        },
                        tt(start, tb),
                        tt(if label == "consumer" { 10 } else { 60 }, tb),
                    )
                    .unwrap();
                    if label == "consumer" {
                        clip.clip_time_in = tt(3, tb);
                        clip.transform.set_position(glam::Vec2::new(1.0, 0.0));
                        clip.add_effect_node(correction());
                        for (time, opacity) in [(3, 0.25), (23, 0.75)] {
                            clip.transform
                                .apply_property_mutation(PropertyMutation::SetKeyframe {
                                    path: Transform2D::OPACITY_PATH.to_owned(),
                                    keyframe: Keyframe::linear(
                                        tt(time, tb),
                                        PropertyValue::Float(opacity),
                                    ),
                                })
                                .unwrap();
                        }
                    }
                    track.add_clip(clip).unwrap();
                }
            }
            if label == "backdrop" {
                for (time, opacity) in [(0, 0.3), (40, 0.8)] {
                    track
                        .opacity
                        .set_exact_keyframe(Keyframe::linear(
                            tt(time, tb),
                            PropertyValue::Float(opacity),
                        ))
                        .unwrap();
                }
            } else if label == "consumer" {
                track.blend_mode = BlendMode::Screen;
                track.opacity.set_static_value(PropertyValue::Float(0.7)).unwrap();
            }
            sequence.video_tracks.push(track);
        }
        let clips = &sequence.video_tracks[2].clips;
        let ids = [clips[0].id, clips[1].id, clips[2].id];
        for (left, right, start) in [(ids[0], ids[1], 18), (ids[1], ids[2], 28)] {
            sequence.video_transitions.push(VideoTransition::cross_dissolve(
                left,
                right,
                mondrian_core::TimelineTimeRange::new(tt(start, tb), tt(4, tb)).unwrap(),
            ));
        }
        let grade = sequence.add_grade_definition("excluded final grade");
        let graph = &mut sequence.grade_definitions[0].versions[0].graph;
        let id = mondrian_core::GradeGraphNodeId::new();
        graph.nodes.push(mondrian_core::GradeGraphNode {
            id,
            kind: mondrian_core::GradeGraphNodeKind::Effect {
                input: graph.output,
                effect: correction(),
            },
        });
        graph.output = id;
        sequence.timeline_grade = Some(grade);
        let left = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: ids[0],
            clip_time: tt(12, tb),
            endpoint: TimelineClipEndpointContext::TransitionLeft {
                transition_id: sequence.video_transitions[0].id,
            },
        };
        let right = TimelineClipExecutionRef {
            clip_id: ids[1],
            clip_time: tt(2, tb),
            endpoint: TimelineClipEndpointContext::TransitionRight {
                transition_id: sequence.video_transitions[0].id,
            },
            ..left
        };
        (sequence, left, right)
    }

    fn composite_solid_input_elements(
        elements: &[TimelineRenderPlanElement],
        scratch: &mut crate::TimelineCompositeScratch,
    ) -> Vec<[f32; 4]> {
        let elements: Vec<_> = elements
            .iter()
            .map(|element| match element {
                TimelineRenderPlanElement::SolidColor(p) => {
                    crate::TimelineCompositeElement::SolidColor(crate::TimelineSolidColorLayer {
                        color: p.color,
                        opacity: p.opacity,
                        blend_mode: p.blend_mode,
                        transform: p.transform,
                        effect_graph: p.effect_graph.clone(),
                        frame_seed: p.frame_seed,
                        processor_input_plan: None,
                    })
                }
                TimelineRenderPlanElement::Adjustment(p) => {
                    crate::TimelineCompositeElement::Adjustment(crate::TimelineAdjustmentLayer {
                        processor_input_plan: None,
                        opacity: p.opacity,
                        blend_policy: p.blend_policy,
                        effect_graph: p.effect_graph.clone(),
                        frame_seed: p.frame_seed,
                    })
                }
                unexpected => panic!("unexpected input dependency: {unexpected:?}"),
            })
            .collect();
        crate::composite_timeline_elements_color_frame_with_diagnostics(
            2,
            1,
            &elements,
            crate::TimelineCompositeOptions::default(),
            crate::TimelineEffectColorRuntime::new(
                &mondrian_core::ColorEngine::mondrian_standard(),
                WorkingColorSpace::LinearRec709,
                mondrian_core::ImageSampling::UNIT_SQUARE,
            ),
            scratch,
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .expect("ordinary Float32 compositor")
        .frame
        .rgba_f32()
        .data
        .clone()
    }

    #[test]
    fn complete_transition_input_matches_ordinary_pixels_at_historical_field_times() {
        for disabled_left in [false, true] {
            let (mut sequence, left, right) = complete_transition_input_fixture();
            sequence.video_tracks[2].clips[0].is_disabled = disabled_left;
            let frozen = sequence.clone();
            let program = PreparedVisualProgram::prepare(&sequence).unwrap();
            let tb = sequence.time_base();
            let fields = Rational::new(tb.num, tb.den * 2);
            // Live edits after preparation must not alter the captured canvas.
            sequence.video_tracks[0].clips[0].is_disabled = true;
            sequence.video_tracks[2].clips[0]
                .transform
                .set_position(glam::Vec2::splat(999.0));
            let mut scratch = crate::TimelineCompositeScratch::default();
            for (placement, field) in [(left, 33), (left, 57), (right, 39)] {
                let time = tt(field, fields);
                let elements = scratch
                    .evaluate_prepared_transition_input_elements(&program, placement, time, fields)
                    .expect("complete requested-time input");
                let actual = composite_solid_input_elements(&elements, &mut scratch);
                let uncached = evaluate_prepared_transition_input_elements_uncached(
                    &program, placement, time, fields,
                )
                .expect("complete input planning needs no mutable Session loan");
                assert_eq!(uncached.len(), elements.len());
                let uncached_pixels = composite_solid_input_elements(&uncached, &mut scratch);
                let endpoint = frozen.video_tracks[2]
                    .clips
                    .iter()
                    .find(|clip| clip.id == placement.clip_id)
                    .unwrap();
                // Independently author a normal stack containing only the
                // incoming Tracks and this endpoint, active at the same instant.
                let mut control = frozen.clone();
                control.video_transitions.clear();
                control.video_tracks.truncate(3);
                control.timeline_grade = None;
                let mut clip = endpoint.clone();
                clip.clip_time_in = clip.timeline_to_clip_time(time).unwrap();
                clip.position = time;
                clip.duration = tt(1, tb);
                control.video_tracks[2].clips.clear();
                control.video_tracks[2].add_clip(clip).unwrap();
                let control = PreparedVisualProgram::prepare(&control).unwrap();
                let mut control_scratch = crate::TimelineCompositeScratch::default();
                let expected = control_scratch
                    .evaluate_prepared_visual_program(
                        &control,
                        TimelineEvaluationRequest::export(fp(field, fields)),
                    )
                    .unwrap();
                let expected =
                    composite_solid_input_elements(&expected.elements, &mut control_scratch);
                assert_eq!(actual.len(), expected.len());
                assert_eq!(uncached_pixels.len(), expected.len());
                for (a, b) in actual
                    .iter()
                    .flatten()
                    .chain(uncached_pixels.iter().flatten())
                    .zip(expected.iter().flatten().cycle())
                {
                    assert!(
                        (a - b).abs() < 1e-6,
                        "input pixel {a} differs from ordinary {b}"
                    );
                }
                assert_eq!(elements.len(), if endpoint.is_disabled { 2 } else { 3 });
                for element in &elements {
                    let seed = match element {
                        TimelineRenderPlanElement::SolidColor(p) => p.frame_seed,
                        TimelineRenderPlanElement::Adjustment(p) => p.frame_seed,
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        seed, field,
                        "every incoming value retains the caller's field grid"
                    );
                }
                if !endpoint.is_disabled {
                    assert_ne!(
                        actual[0], actual[1],
                        "transformed endpoint must affect pixels"
                    );
                    let TimelineRenderPlanElement::SolidColor(input) = elements.last().unwrap()
                    else {
                        unreachable!()
                    };
                    assert_eq!(input.placement.endpoint, placement.endpoint);
                    assert_eq!(
                        input.placement.clip_time,
                        endpoint.timeline_to_clip_time(time).unwrap()
                    );
                    assert!(!input.effect_graph.graph().is_identity());
                }
            }
        }
    }

    #[test]
    fn complete_transition_input_admits_only_its_actual_dependencies() {
        let (mut sequence, left, _) = complete_transition_input_fixture();
        let tb = sequence.time_base();
        let missing = || {
            mondrian_core::effect_data::EffectNode::new(mondrian_effects::EffectType::External(
                "missing.input.dependency".to_owned(),
            ))
        };
        sequence.video_tracks[3].clips[0].add_effect_node(missing());
        sequence.video_tracks[2].clips[2].add_effect_node(missing());
        sequence.video_transitions[1].transition_type =
            mondrian_timeline::VideoTransitionType::External {
                definition_id: "missing.later.transition".to_owned(),
            };
        let graph = &mut sequence.grade_definitions[0].versions[0].graph;
        let mondrian_core::GradeGraphNodeKind::Effect { effect, .. } = &mut graph.nodes[1].kind
        else {
            unreachable!()
        };
        *effect = missing();
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        let mut scratch = crate::TimelineCompositeScratch::default();
        assert!(
            scratch
                .evaluate_prepared_visual_program(
                    &program,
                    TimelineEvaluationRequest::export(fp(28, tb)),
                )
                .is_err(),
            "ordinary Timeline really encounters excluded unavailable work"
        );
        assert_eq!(
            scratch
                .evaluate_prepared_transition_input_elements(&program, left, tt(28, tb), tb,)
                .expect("upper, final Grade and later consumer Transition are excluded")
                .len(),
            3
        );
        assert_eq!(
            evaluate_prepared_transition_input_elements_uncached(&program, left, tt(28, tb), tb,)
                .expect("only actual dependencies are admitted without residency")
                .len(),
            3
        );
        sequence.video_tracks[0].clips[0].add_effect_node(missing());
        let blocked = PreparedVisualProgram::prepare(&sequence).unwrap();
        let error = scratch
            .evaluate_prepared_transition_input_elements(&blocked, left, tt(28, tb), tb)
            .expect_err("an actual incoming dependency cannot be skipped");
        assert!(error.to_string().contains("missing.input.dependency"));
        let error =
            evaluate_prepared_transition_input_elements_uncached(&blocked, left, tt(28, tb), tb)
                .expect_err("uncached planning cannot bypass an actual unavailable dependency");
        assert!(error.to_string().contains("missing.input.dependency"));
    }

    #[test]
    fn cross_dissolve_plan_uses_unclamped_endpoint_source_times_and_exact_progress() {
        let mut sequence = Sequence::new("cross dissolve render plan");
        let time_base = sequence.time_base();
        let mut left =
            Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("left");
        left.set_source_origin(tt(5, time_base)).expect("set source origin");
        let mut right =
            Clip::new(AssetId::new(), tt(10, time_base), tt(10, time_base)).expect("right");
        right.set_source_origin(tt(20, time_base)).expect("set source origin");
        let (left_id, right_id) = (left.id, right.id);
        sequence.video_tracks[0].add_clip(left).expect("left placement");
        sequence.video_tracks[0].add_clip(right).expect("right placement");
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(tt(8, time_base), tt(4, time_base))
                .expect("transition range"),
        ));
        sequence.validate_author_identities().expect("valid author graph");

        let plan = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::export(fp(10, time_base)),
        )
        .expect("transition plan");
        assert_eq!(plan.diagnostics.active_visual_items, 1);
        assert_eq!(plan.len(), 1);
        let TimelineRenderPlanElement::CrossDissolve(transition) = &plan.elements[0] else {
            panic!("expected one Cross Dissolve");
        };
        assert_eq!(transition.progress, 0.5);
        let TimelineTransitionInputPlan::Media(left) = &transition.left else {
            panic!("left input must be media");
        };
        let TimelineTransitionInputPlan::Media(right) = &transition.right else {
            panic!("right input must be media");
        };
        assert_eq!(left.source_sample.time(), tt(15, time_base));
        assert_eq!(right.source_sample.time(), tt(20, time_base));

        let start = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::export(fp(8, time_base)),
        )
        .expect("transition start plan");
        let TimelineRenderPlanElement::CrossDissolve(start) = &start.elements[0] else {
            panic!("expected Cross Dissolve at start");
        };
        assert_eq!(start.progress, 0.0);
        let TimelineTransitionInputPlan::Media(right) = &start.right else {
            panic!("right input must be media");
        };
        assert_eq!(right.source_sample.time(), tt(18, time_base));
    }

    #[test]
    fn unavailable_transition_definition_fails_closed() {
        let mut sequence = Sequence::new("missing external transition");
        let time_base = sequence.time_base();
        let left = Clip::new(AssetId::new(), tt(0, time_base), tt(10, time_base)).expect("left");
        let right = Clip::new(AssetId::new(), tt(10, time_base), tt(10, time_base)).expect("right");
        let (left_id, right_id) = (left.id, right.id);
        sequence.video_tracks[0].add_clip(left).expect("left placement");
        sequence.video_tracks[0].add_clip(right).expect("right placement");
        let mut transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(tt(8, time_base), tt(4, time_base))
                .expect("transition range"),
        );
        transition.transition_type = mondrian_timeline::VideoTransitionType::External {
            definition_id: "vendor.missing.transition".to_owned(),
        };
        sequence.video_transitions.push(transition);

        let error = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::preview(fp(10, time_base), 1.0),
        )
        .expect_err("missing external definition must not substitute Cross Dissolve");
        assert!(error.to_string().contains("unavailable definition"));
    }

    #[derive(Debug, PartialEq)]
    enum RenderPlanSemanticElement {
        Media {
            asset_id: AssetId,
            color_space_override: Option<ColorSpace>,
            pixel_aspect_ratio_override: Option<PixelAspectRatio>,
            field_order_override: Option<FieldOrder>,
            alpha_interpretation: AlphaInterpretation,
            source_time: TimelineTime,
            opacity: f32,
            blend_mode: BlendMode,
            transform: [f32; 6],
            frame_seed: i64,
            auto_tone_map: bool,
        },
        Adjustment {
            opacity: f32,
            blend_policy: mondrian_core::EffectPassBlendPolicy,
            frame_seed: i64,
        },
        SolidColor {
            color: Color,
            opacity: f32,
            blend_mode: BlendMode,
            transform: [f32; 6],
            frame_seed: i64,
        },
        BasicTitle {
            title: EvaluatedBasicTitle,
            opacity: f32,
            blend_mode: BlendMode,
            transform: [f32; 6],
            frame_seed: i64,
        },
        RegisteredTransition {
            definition_key: String,
            occurrence: mondrian_effects::EffectProcessorOccurrenceId,
            params: serde_json::Value,
            time: TimelineTime,
            seed: i64,
        },
        NestedSequence {
            sequence_id: SequenceId,
            source_time: TimelineTime,
            color_processing: NestedColorProcessing,
            opacity: f32,
            blend_mode: BlendMode,
            transform: [f32; 6],
            frame_seed: i64,
        },
        CrossDissolve {
            left: RenderPlanSemanticTransitionInput,
            right: RenderPlanSemanticTransitionInput,
            progress: f64,
        },
        TimelineGrade {
            graph_signature: u64,
            frame_seed: i64,
        },
    }

    #[derive(Debug, PartialEq)]
    enum RenderPlanSemanticTransitionInput {
        Transparent,
        Media {
            asset_id: AssetId,
            source_time: TimelineTime,
        },
        SolidColor {
            color: Color,
        },
        BasicTitle {
            title: EvaluatedBasicTitle,
        },
        NestedSequence {
            sequence_id: SequenceId,
            source_time: TimelineTime,
        },
    }

    fn preview_semantic_signature(plan: &TimelineRenderPlan) -> Vec<RenderPlanSemanticElement> {
        plan.elements
            .iter()
            .map(|element| match element {
                TimelineRenderPlanElement::RegisteredTransition(plan) => {
                    RenderPlanSemanticElement::RegisteredTransition {
                        definition_key: plan.evaluator().definition_key().into(),
                        occurrence: plan.evaluator().binding().author_occurrence_id().unwrap(),
                        params: plan.parameters().clone(),
                        time: plan.sequence_time(),
                        seed: plan.frame_seed(),
                    }
                }
                TimelineRenderPlanElement::Media(media) => RenderPlanSemanticElement::Media {
                    asset_id: media.asset_id,
                    color_space_override: media.color_space_override,
                    pixel_aspect_ratio_override: media.pixel_aspect_ratio_override,
                    field_order_override: media.field_order_override,
                    alpha_interpretation: media.alpha_interpretation,
                    source_time: media.source_sample.time(),
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform: media.transform,
                    frame_seed: media.frame_seed,
                    auto_tone_map: media.auto_tone_map,
                },
                TimelineRenderPlanElement::Adjustment(adjustment) => {
                    RenderPlanSemanticElement::Adjustment {
                        opacity: adjustment.opacity,
                        blend_policy: adjustment.blend_policy,
                        frame_seed: adjustment.frame_seed,
                    }
                }
                TimelineRenderPlanElement::SolidColor(solid) => {
                    RenderPlanSemanticElement::SolidColor {
                        color: solid.color,
                        opacity: solid.opacity,
                        blend_mode: solid.blend_mode,
                        transform: solid.transform,
                        frame_seed: solid.frame_seed,
                    }
                }
                TimelineRenderPlanElement::BasicTitle(title) => {
                    RenderPlanSemanticElement::BasicTitle {
                        title: title.title.clone(),
                        opacity: title.opacity,
                        blend_mode: title.blend_mode,
                        transform: title.transform,
                        frame_seed: title.frame_seed,
                    }
                }
                TimelineRenderPlanElement::NestedSequence(nested) => {
                    RenderPlanSemanticElement::NestedSequence {
                        sequence_id: nested.sequence_id,
                        source_time: nested.source_sample.time(),
                        color_processing: nested.color_processing,
                        opacity: nested.opacity,
                        blend_mode: nested.blend_mode,
                        transform: nested.transform,
                        frame_seed: nested.frame_seed,
                    }
                }
                TimelineRenderPlanElement::CrossDissolve(transition) => {
                    RenderPlanSemanticElement::CrossDissolve {
                        left: transition_input_signature(&transition.left),
                        right: transition_input_signature(&transition.right),
                        progress: transition.progress,
                    }
                }
                TimelineRenderPlanElement::TimelineGrade(grade) => {
                    RenderPlanSemanticElement::TimelineGrade {
                        graph_signature: grade.effect_graph.signature_hash(),
                        frame_seed: grade.frame_seed,
                    }
                }
            })
            .collect()
    }

    fn transition_input_signature(
        input: &TimelineTransitionInputPlan,
    ) -> RenderPlanSemanticTransitionInput {
        match input {
            TimelineTransitionInputPlan::Transparent => {
                RenderPlanSemanticTransitionInput::Transparent
            }
            TimelineTransitionInputPlan::Media(media) => RenderPlanSemanticTransitionInput::Media {
                asset_id: media.asset_id,
                source_time: media.source_sample.time(),
            },
            TimelineTransitionInputPlan::SolidColor(solid) => {
                RenderPlanSemanticTransitionInput::SolidColor { color: solid.color }
            }
            TimelineTransitionInputPlan::BasicTitle(title) => {
                RenderPlanSemanticTransitionInput::BasicTitle { title: title.title.clone() }
            }
            TimelineTransitionInputPlan::NestedSequence(nested) => {
                RenderPlanSemanticTransitionInput::NestedSequence {
                    sequence_id: nested.sequence_id,
                    source_time: nested.source_sample.time(),
                }
            }
        }
    }

    #[test]
    fn effect_pass_mix_real_default_and_selected_normal_adjustment_preserve_coverage() {
        // Exercise the actual author Clip and sole Preview/Export plan compiler.
        // Track Screen plus an explicit user Normal selection must still mix.
        for explicitly_normal in [false, true] {
            let mut sequence = Sequence::new("actual adjustment Mix");
            let rate = sequence.time_base();
            sequence.settings.resolution = Resolution { width: 1, height: 1 };
            if explicitly_normal {
                sequence.video_tracks[0].blend_mode = BlendMode::Screen;
            }
            let mut clip = Clip::new_adjustment_layer(AssetId::new(), tt(0, rate), tt(10, rate))
                .expect("real clip");
            if explicitly_normal {
                clip.blend_mode = Some(BlendMode::Normal);
            }
            clip.effects.push(
                mondrian_effects::instantiate_effect_node(
                    mondrian_effects::EffectType::GaussianBlur,
                )
                .expect("actual authorable effect"),
            );
            sequence.video_tracks[0].add_clip(clip).expect("actual placement");
            for request in [
                TimelineEvaluationRequest::preview(fp(2, rate), 1.0),
                TimelineEvaluationRequest::export(fp(2, rate)),
            ] {
                let plan = evaluate_timeline_render_plan(&sequence, request).expect("sole plan");
                let TimelineRenderPlanElement::Adjustment(adjustment) = &plan.elements[0] else {
                    panic!("real adjustment")
                };
                assert!(
                    !adjustment.effect_graph.graph().is_identity(),
                    "real blur is not an identity shortcut"
                );
                let samples = [[-0.5, 3.0, 0.8, 0.5]];
                let input = mondrian_effects::EffectFloatFrameView::new(
                    mondrian_effects::EffectFrameExtent::new(1, 1),
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &samples,
                );
                let output = mondrian_effects::apply_compiled_effect_graph_pass_rgba_f32(
                    input,
                    &adjustment.effect_graph,
                    adjustment.opacity,
                    adjustment.blend_policy,
                    adjustment.frame_seed,
                )
                .expect("real effect pass");
                assert_eq!(
                    output.alpha(),
                    mondrian_core::ColorFrameAlpha::StraightCoverage
                );
                for (actual, expected) in output.pixels()[0].into_iter().zip(samples[0]) {
                    assert!((actual-expected).abs() < 1e-6, "canonical Normal adjustment must preserve constant image: actual={actual}, expected={expected}");
                }
            }
        }
    }
}

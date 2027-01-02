use mondrian_core::{
    timeline_data::{
        AlphaInterpretation, ClipContent, FieldOrder, FlatActiveClip, FlatVideoTransition,
        FlatVideoTransitionDefinition, FlatVisualItem, NestedColorProcessing, PixelAspectRatio,
        RenderPlanSource, TimelineClipEndpointContext, TimelineClipExecutionRef,
    },
    types::{AssetId, BlendMode, Color, ColorSpace, FramePosition, Rational, SequenceId},
    ClipId, ColorEncodingSpec, EvaluatedBasicTitle, FrameRounding, MondrianError, Result,
    SmpteCountingMode, TimelineDisplayFormat, TimelineTime, TitleClipInfo, TitleMetadataField,
    TitleMetadataLine, TitleTimecode, TitleTimecodeSource, VisualSourceReference,
    VisualSourceRetime, VisualSourceTimeSample, WorkingColorSpace,
};
use mondrian_effects::{CompiledEffectGraph, EffectExecutionSession};
use mondrian_timeline::visual_schedule::{
    AuxiliaryClipAdmissionError, PreparedAuxiliaryClipSample,
};
use std::collections::HashMap;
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

    /// Recover a file-backed placement's interpretation for any of its sample instants.
    pub fn media_for_placement(
        &self,
        placement: TimelineClipExecutionRef,
    ) -> Option<&TimelineMediaPlan> {
        let matches_placement = |candidate: &TimelineMediaPlan| {
            candidate.placement
                == TimelineClipExecutionRef {
                    clip_time: candidate.placement.clip_time,
                    ..placement
                }
        };
        self.elements.iter().find_map(|element| match element {
            TimelineRenderPlanElement::Media(media) if matches_placement(media) => Some(media),
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                [&transition.left, &transition.right].into_iter().find_map(|input| match input {
                    TimelineTransitionInputPlan::Media(media) if matches_placement(media) => {
                        Some(media)
                    }
                    _ => None,
                })
            }
            _ => None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TimelineMediaPlan {
    /// Prepared even when motion replay emits identity on this frame.
    pub analysis: Option<Arc<crate::clip_motion::AnalysisEvidence>>,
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

impl TimelineMediaPlan {
    /// Select a fixed frame on the source's interpretation grid, independently
    /// of the current Clip placement, source target, or retime direction.
    ///
    /// The caller supplies the already-admitted video stream and availability
    /// from the same source revision. The decoder still owns PTS selection,
    /// so a variable-rate source uses the grid as a time coordinate rather than
    /// as an ordinal into decoded packets. Out-of-range or unproven samples
    /// return `None`; they do not read another frame as a calibration substitute.
    pub fn fixed_source_frame(
        &self,
        frame_index: u32,
        stream: &mondrian_media::VideoStreamInfo,
        available: mondrian_timeline::PictureSourceExtent,
    ) -> std::result::Result<
        Option<mondrian_core::SourceSampleTarget>,
        mondrian_core::TimelineTimeError,
    > {
        use mondrian_core::SourceSampleTarget;
        use mondrian_timeline::PictureSourceExtent;

        let at_zero = SourceSampleTarget::covering(TimelineTime::ZERO);
        let PictureSourceExtent::TimelineRange(range) = available else {
            return Ok((frame_index == 0).then_some(at_zero));
        };
        if frame_index == 0 {
            return Ok(range.contains(TimelineTime::ZERO)?.then_some(at_zero));
        }
        let inferred = stream.frame_rate_proven.then_some(stream.frame_rate);
        let Some(rate) = self.frame_rate_override.or(inferred) else {
            return Ok(None);
        };
        let position =
            FramePosition::new(i64::from(frame_index), Rational::new(rate.den, rate.num));
        let time = TimelineTime::from_frame_position(position)?;
        Ok(range.contains(time)?.then_some(SourceSampleTarget::covering(time)))
    }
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
    /// Optional Clip picture to exclude from the owner Sequence's composite.
    original_media_to_hide: Option<ClipId>,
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

impl TimelineRenderPlanElement {
    /// Visit compiled graphs in execution order with their exact consumer
    /// occurrence. The Timeline Grade has no Clip placement.
    pub fn visit_effect_graphs<E>(
        &self,
        mut visit: impl FnMut(
            Option<TimelineClipExecutionRef>,
            &Arc<CompiledEffectGraph>,
        ) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        match self {
            Self::Media(layer) => visit(Some(layer.placement), &layer.effect_graph),
            Self::Adjustment(layer) => visit(Some(layer.placement), &layer.effect_graph),
            Self::SolidColor(layer) => visit(Some(layer.placement), &layer.effect_graph),
            Self::BasicTitle(layer) => visit(Some(layer.placement), &layer.effect_graph),
            Self::NestedSequence(layer) => visit(Some(layer.placement), &layer.effect_graph),
            Self::TimelineGrade(layer) => visit(None, &layer.effect_graph),
            // Named producers resolve and evaluate their endpoint graphs on demand.
            Self::RegisteredTransition(_) => Ok(()),
            Self::CrossDissolve(transition) => {
                for input in [&transition.left, &transition.right] {
                    match input {
                        TimelineTransitionInputPlan::Transparent => {}
                        TimelineTransitionInputPlan::Media(layer) => {
                            visit(Some(layer.placement), &layer.effect_graph)?
                        }
                        TimelineTransitionInputPlan::SolidColor(layer) => {
                            visit(Some(layer.placement), &layer.effect_graph)?
                        }
                        TimelineTransitionInputPlan::BasicTitle(layer) => {
                            visit(Some(layer.placement), &layer.effect_graph)?
                        }
                        TimelineTransitionInputPlan::NestedSequence(layer) => {
                            visit(Some(layer.placement), &layer.effect_graph)?
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

/// One independent Clip raster requested by a different visual consumer.
#[derive(Debug, Clone)]
pub struct PreparedAuxiliaryClipSource {
    /// Exact source occurrence at the selected Clip-local time.
    pub placement: TimelineClipExecutionRef,
    /// Boundary decision in the consumer's Sequence time domain.
    pub time: VisualSourceTimeSample,
    /// The source's own transform, interpretation and compiled processing.
    /// None means transparent coverage.
    pub element: Option<TimelineRenderPlanElement>,
}

/// Distinguishes inadmissible Clip addresses from failures evaluating a source.
#[derive(Debug, thiserror::Error)]
pub enum PreparedAuxiliaryClipSourceError {
    /// The address or sample failed Timeline admission.
    #[error(transparent)]
    Admission(#[from] AuxiliaryClipAdmissionError),
    /// The admitted Clip failed preparation in its frozen visual program.
    #[error("auxiliary Clip plan failed: {0}")]
    Plan(#[from] MondrianError),
}

/// Lower a retimed Clip source using the same processing evaluator as the
/// ordinary visual plan. Retain its own source frame seed and placement.
pub fn prepare_auxiliary_clip_source(
    program: &PreparedVisualProgram,
    consumer: TimelineClipExecutionRef,
    source_id: ClipId,
    retime: VisualSourceRetime,
    session: &mut EffectExecutionSession,
) -> std::result::Result<PreparedAuxiliaryClipSource, PreparedAuxiliaryClipSourceError> {
    let schedule = program.schedule();
    let sample = schedule.evaluate_auxiliary_clip(consumer, source_id, retime)?;
    Ok(PreparedAuxiliaryClipSource {
        placement: sample.placement(),
        time: sample.time(),
        element: compile_auxiliary_clip_sample(program, &sample, session, None)?,
    })
}

pub(crate) fn compile_auxiliary_clip_sample(
    program: &PreparedVisualProgram,
    sample: &PreparedAuxiliaryClipSample,
    session: &mut EffectExecutionSession,
    title_assets: Option<&mondrian_core::TitleAssetMetadata>,
) -> Result<Option<TimelineRenderPlanElement>> {
    let schedule = program.schedule();
    let placement = sample.placement();
    let source_time = schedule.clip_to_sequence_time(placement, placement.clip_time)?;
    if let Some(source) = sample.source() {
        let time_base = schedule.source_time_base();
        let frame_rate = Rational::new(time_base.den, time_base.num);
        let frame_seed = source_time
            .to_frame_position(frame_rate, FrameRounding::Floor)
            .map_err(MondrianError::from)?
            .frame;
        compile_flat_clip(
            source.clone(),
            placement.endpoint,
            schedule,
            VisualEvaluationFrame { time: source_time, seed: frame_seed, title_assets },
            &mut TimelineEvaluationDiagnostics::default(),
            &mut SessionPreparedClipEffectResolver {
                program,
                session,
                lighting: FrameSceneLighting::default(),
            },
        )
    } else {
        Ok(None)
    }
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
    evaluate_timeline_render_plan_with_effects(source, request, &mut effects, None)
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
    let mut effects =
        PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() };
    validate_prepared_auxiliary_policy(program, request)?;
    evaluate_timeline_render_plan_with_effects(program.schedule(), request, &mut effects, None)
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
    evaluate_prepared_visual_program_with_title_assets(program, request, session, None)
}

pub(crate) fn evaluate_prepared_visual_program_with_title_assets(
    program: &PreparedVisualProgram,
    request: TimelineEvaluationRequest,
    session: &mut EffectExecutionSession,
    title_assets: Option<&mondrian_core::TitleAssetMetadata>,
) -> Result<TimelineRenderPlan> {
    validate_prepared_auxiliary_policy(program, request)?;
    let mut effects = SessionPreparedClipEffectResolver {
        program,
        session,
        lighting: FrameSceneLighting::default(),
    };
    evaluate_timeline_render_plan_with_effects(
        program.schedule(),
        request,
        &mut effects,
        title_assets,
    )
}

/// Re-evaluate the original frozen program after this Sequence sample's host
/// source wave has proved addressed auxiliary inputs unavailable. Decisions are
/// local to this evaluation and never update author data or the program cache.
/// Pending, cancellation, and invalid pixel/format results are not unavailable
/// source decisions and must retain their original host behavior.
pub fn evaluate_prepared_visual_program_for_auxiliary_preview(
    program: &PreparedVisualProgram,
    request: TimelineEvaluationRequest,
    unavailable: &[mondrian_core::VisualSourceReference],
) -> Result<TimelineRenderPlan> {
    validate_prepared_auxiliary_policy(program, request)?;
    if !program.auxiliary_preview_enabled() {
        return Err(MondrianError::EffectGraphEvaluationFailed {
            reason: "auxiliary Preview source decisions require a Preview program".to_owned(),
        });
    }
    let mut effects = AuxiliaryPreviewClipEffectResolver {
        program,
        unavailable,
        lighting: FrameSceneLighting::default(),
    };
    evaluate_timeline_render_plan_with_effects(program.schedule(), request, &mut effects, None)
}

fn validate_prepared_auxiliary_policy(
    program: &PreparedVisualProgram,
    request: TimelineEvaluationRequest,
) -> Result<()> {
    if matches!(
        request.intent,
        TimelineRenderIntent::Export | TimelineRenderIntent::ReferenceOutput
    ) {
        program.ensure_strict_auxiliary_policy()?;
    }
    Ok(())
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
        &mut SessionPreparedClipEffectResolver {
            program,
            session,
            lighting: FrameSceneLighting::default(),
        },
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
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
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
        VisualEvaluationFrame {
            time: sequence_time,
            seed: crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
            title_assets: None,
        },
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
        &mut SessionPreparedClipEffectResolver {
            program,
            session,
            lighting: FrameSceneLighting::default(),
        },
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
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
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
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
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
        VisualEvaluationFrame {
            time: sequence_time,
            seed: crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
            title_assets: None,
        },
        &mut TimelineEvaluationDiagnostics::default(),
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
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
        VisualEvaluationFrame {
            time: sequence_time,
            seed: crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
            title_assets: None,
        },
        &mut TimelineEvaluationDiagnostics::default(),
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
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
        VisualEvaluationFrame {
            time: sequence_time,
            seed: crate::prepared_visual_program::visual_frame_seed(sequence_time, grid),
            title_assets: None,
        },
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
    fn prepared_program(&self) -> Option<&PreparedVisualProgram>;
    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>>;

    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        let _ = placement;
        Ok(graph.requires_source_image())
    }

    /// Bind frozen scene-light values into a lighting-dependent graph.
    fn scene_lighting(
        &mut self,
        graph: &Arc<CompiledEffectGraph>,
        _sequence_time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        Ok(Arc::clone(graph))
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

#[derive(Default)]
pub(crate) struct FrameSceneLighting(Option<(TimelineTime, Arc<mondrian_effects::SceneLighting>)>);

impl FrameSceneLighting {
    /// Bind the root and each historical tap on the same exact Sequence clock.
    /// Only procedural solids own the complete canvas grid at this point.
    /// A decoded picture, title or nested surface needs its actual interpretation
    /// and placement. Without that evidence the projection stays unbound, so
    /// kernels requiring direction fail explicitly instead of using identity.
    pub(crate) fn bind_temporal(
        &mut self,
        program: &PreparedVisualProgram,
        placement: TimelineClipExecutionRef,
        request: &mondrian_effects::EffectTemporalExecutionRequest,
        clip_time: TimelineTime,
        graph: Arc<CompiledEffectGraph>,
    ) -> Result<Arc<CompiledEffectGraph>> {
        if !graph.requires_scene_lighting() && !graph.requires_scene_camera() {
            return Ok(graph);
        }
        let schedule = program.schedule();
        let sequence_time = schedule.clip_to_sequence_time(placement, clip_time)?;
        let frozen = self.bind(program, &graph, sequence_time)?;
        if !frozen.requires_scene_projection()
            || !matches!(
                schedule.clip_content(placement)?,
                ClipContent::SolidColor { .. }
            )
        {
            return Ok(frozen);
        }

        let author = program.materialization_contract().author_resolution();
        let sampled = mondrian_core::Resolution {
            width: request.frame_extent().width(),
            height: request.frame_extent().height(),
        };
        let matrix = schedule.clip_at_sequence_time(placement, sequence_time)?.transform_matrix;
        let projection =
            project_affine_to_sampled_extents(matrix, author, sampled, author, sampled)
                .and_then(|projected| {
                    mondrian_effects::SceneProjection::from_layer(projected, request.sampling())
                        .ok()
                })
                .ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("invalid scene projection at {sequence_time:?}"),
                })?;
        Ok(frozen.bind_scene_lighting(None, Some(projection)))
    }

    pub(crate) fn bind(
        &mut self,
        program: &PreparedVisualProgram,
        graph: &Arc<CompiledEffectGraph>,
        time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        let graph = if graph.requires_scene_camera() {
            graph.bind_scene_camera(program.scene_camera_at(time)?)
        } else {
            Arc::clone(graph)
        };
        if !graph.requires_scene_lighting() {
            return Ok(graph);
        }
        if self.0.as_ref().is_none_or(|(cached_time, _)| *cached_time != time) {
            let samples = program.scene_lights_at(time)?;
            let lighting = mondrian_effects::SceneLighting::freeze(&samples).map_err(|error| {
                MondrianError::EffectGraphEvaluationFailed {
                    reason: format!("composition lighting at {time:?}: {error}"),
                }
            })?;
            self.0 = Some((time, Arc::new(lighting)));
        }
        Ok(graph.bind_scene_lighting(self.0.as_ref().map(|(_, lighting)| lighting), None))
    }
}

struct AuxiliaryPreviewClipEffectResolver<'a> {
    program: &'a PreparedVisualProgram,
    unavailable: &'a [mondrian_core::VisualSourceReference],
    lighting: FrameSceneLighting,
}

impl ClipEffectResolver for AuxiliaryPreviewClipEffectResolver<'_> {
    fn prepared_program(&self) -> Option<&PreparedVisualProgram> {
        Some(self.program)
    }

    fn scene_lighting(
        &mut self,
        graph: &Arc<CompiledEffectGraph>,
        sequence_time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        self.lighting.bind(self.program, graph, sequence_time)
    }

    fn evaluate(&mut self, clip: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>> {
        self.program.evaluate_clip_effects_for_auxiliary_preview(
            clip.clip_id,
            clip.clip_time,
            self.unavailable,
        )
    }

    fn evaluate_timeline_grade(
        &mut self,
        sequence_time: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        self.program
            .evaluate_timeline_grade_for_auxiliary_preview(sequence_time, self.unavailable)
    }

    fn admit_transition(&mut self, transition: &FlatVideoTransition) -> Result<()> {
        self.program.ensure_transition_ready(transition.transition_id)
    }
}

#[cfg(test)]
struct DirectClipEffectResolver {
    working_color_space: WorkingColorSpace,
}

#[cfg(test)]
impl ClipEffectResolver for DirectClipEffectResolver {
    fn prepared_program(&self) -> Option<&PreparedVisualProgram> {
        None
    }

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
    lighting: FrameSceneLighting,
}

impl ClipEffectResolver for PreparedClipEffectResolver<'_> {
    fn prepared_program(&self) -> Option<&PreparedVisualProgram> {
        Some(self.program)
    }

    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        self.program.clip_requires_source_image(placement, graph)
    }

    fn scene_lighting(
        &mut self,
        graph: &Arc<CompiledEffectGraph>,
        sequence_time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        self.lighting.bind(self.program, graph, sequence_time)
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
    lighting: FrameSceneLighting,
}

pub(crate) fn compile_clip_effect_input_sample(
    program: &PreparedVisualProgram,
    input: &crate::PreparedClipEffectInputSample,
    title_assets: Option<&mondrian_core::TitleAssetMetadata>,
) -> Result<TimelineRenderPlanElement> {
    let sample = input.sample();
    let mut source =
        sample
            .source()
            .cloned()
            .ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
                reason: "historical Clip input has no source picture".into(),
            })?;
    let placement = sample.placement();
    let schedule = program.schedule();
    let time = schedule.clip_to_sequence_time(placement, placement.clip_time)?;
    // This plan prepares the source-local value. Placement blending happens
    // only when the current Clip is composited in its parent.
    source.opacity = 1.0;
    source.blend_mode = mondrian_core::BlendMode::Normal;
    compile_flat_clip(
        source,
        placement.endpoint,
        schedule,
        VisualEvaluationFrame { time, seed: input.frame_seed(), title_assets },
        &mut TimelineEvaluationDiagnostics::default(),
        &mut BoundClipEffectInput { program, graph: input.graph() },
    )?
    .ok_or_else(|| MondrianError::EffectGraphEvaluationFailed {
        reason: "historical Clip input is unavailable in the prepared schedule".into(),
    })
}

struct BoundClipEffectInput<'a> {
    program: &'a PreparedVisualProgram,
    graph: &'a Arc<CompiledEffectGraph>,
}

impl ClipEffectResolver for BoundClipEffectInput<'_> {
    fn prepared_program(&self) -> Option<&PreparedVisualProgram> {
        Some(self.program)
    }

    fn evaluate(&mut self, _: &FlatActiveClip) -> Result<Arc<CompiledEffectGraph>> {
        Ok(Arc::clone(self.graph))
    }

    fn evaluate_timeline_grade(
        &mut self,
        _: TimelineTime,
    ) -> Result<Option<Arc<CompiledEffectGraph>>> {
        Ok(None)
    }

    fn admit_transition(&mut self, _: &FlatVideoTransition) -> Result<()> {
        Ok(())
    }
}

impl ClipEffectResolver for SessionPreparedClipEffectResolver<'_> {
    fn prepared_program(&self) -> Option<&PreparedVisualProgram> {
        Some(self.program)
    }

    fn requires_source_image(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
    ) -> Result<bool> {
        self.program.clip_requires_source_image(placement, graph)
    }

    fn scene_lighting(
        &mut self,
        graph: &Arc<CompiledEffectGraph>,
        sequence_time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>> {
        self.lighting.bind(self.program, graph, sequence_time)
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

#[derive(Clone, Copy)]
struct VisualEvaluationFrame<'a> {
    time: TimelineTime,
    seed: i64,
    title_assets: Option<&'a mondrian_core::TitleAssetMetadata>,
}

fn evaluate_timeline_render_plan_with_effects(
    source: &dyn RenderPlanSource,
    request: TimelineEvaluationRequest,
    effects: &mut dyn ClipEffectResolver,
    title_assets: Option<&mondrian_core::TitleAssetMetadata>,
) -> Result<TimelineRenderPlan> {
    let current_time = validate_timeline_evaluation_position(source, request.position)?;
    let frame = VisualEvaluationFrame {
        time: current_time,
        seed: request.position.frame,
        title_assets,
    };
    let active = source.flat_visual_items_at(current_time)?;
    let mut diagnostics = TimelineEvaluationDiagnostics {
        active_visual_items: active.len(),
        ..Default::default()
    };
    let mut elements = compile_visual_items(active, source, frame, &mut diagnostics, effects)?;

    apply_timecode_original_compositing(&mut elements);

    if let Some(effect_graph) = effects.evaluate_timeline_grade(current_time)? {
        let effect_graph = effects.scene_lighting(&effect_graph, current_time)?;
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

fn apply_timecode_original_compositing(elements: &mut Vec<TimelineRenderPlanElement>) {
    let mut exclusions = HashMap::<ClipId, f64>::new();
    let mut exclude = |title: &TimelineBasicTitlePlan,
                       amount: f64,
                       other_endpoint: Option<&TimelineTransitionInputPlan>| {
        // A transition already attenuates its other endpoint.
        if let Some(id) = title.original_media_to_hide
            && amount > 0.0
            && !matches!(other_endpoint, Some(TimelineTransitionInputPlan::Media(media)) if media.placement.clip_id == id)
        {
            *exclusions.entry(id).or_default() += amount;
        }
    };
    for element in elements.iter() {
        match element {
            TimelineRenderPlanElement::BasicTitle(title) => exclude(title, 1.0, None),
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                if let TimelineTransitionInputPlan::BasicTitle(title) = &transition.left {
                    exclude(title, 1.0 - transition.progress, Some(&transition.right));
                }
                if let TimelineTransitionInputPlan::BasicTitle(title) = &transition.right {
                    exclude(title, transition.progress, Some(&transition.left));
                }
            }
            _ => {}
        }
    }
    if exclusions.is_empty() {
        return;
    }

    let adjust_media = |media: &mut TimelineMediaPlan| {
        if let Some(&amount) = exclusions.get(&media.placement.clip_id) {
            media.opacity *= ((1.0 - amount).max(0.0)) as f32;
        }
        media.opacity > 0.0
    };
    elements.retain_mut(|element| match element {
        TimelineRenderPlanElement::Media(media) => adjust_media(media),
        TimelineRenderPlanElement::CrossDissolve(transition) => {
            for input in [&mut transition.left, &mut transition.right] {
                if let TimelineTransitionInputPlan::Media(media) = input
                    && !adjust_media(media)
                {
                    *input = TimelineTransitionInputPlan::Transparent;
                }
            }
            true
        }
        _ => true,
    });
}

fn compile_visual_items(
    active: Vec<FlatVisualItem>,
    source: &dyn RenderPlanSource,
    frame: VisualEvaluationFrame<'_>,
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
                    frame,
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
                    frame,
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
    frame: VisualEvaluationFrame<'_>,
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
                frame,
                diagnostics,
                effects,
            )?;
            let right = compile_transition_input(
                right,
                TimelineClipEndpointContext::TransitionRight {
                    transition_id: transition.transition_id,
                },
                source,
                frame,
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
                effects.registered_transition(transition.transition_id, frame.time, frame.seed)?,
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
    frame: VisualEvaluationFrame<'_>,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<TimelineTransitionInputPlan> {
    if clip.is_disabled || clip.opacity.clamp(0.0, 1.0) <= 0.0 {
        return Ok(TimelineTransitionInputPlan::Transparent);
    }
    let Some(element) = compile_flat_clip(clip, endpoint, source, frame, diagnostics, effects)?
    else {
        return Ok(TimelineTransitionInputPlan::Transparent);
    };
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
    frame: VisualEvaluationFrame<'_>,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Option<TimelineRenderPlanElement>> {
    let opacity = ac.opacity.clamp(0.0, 1.0);
    if ac.is_disabled || opacity <= 0.0 {
        diagnostics.skipped_zero_opacity += 1;
        return Ok(None);
    }
    lower_flat_clip(ac, endpoint, source, frame, opacity, diagnostics, effects)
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
    let Some(element) = lower_flat_clip(
        clip,
        placement.endpoint,
        schedule,
        VisualEvaluationFrame {
            time: sequence_time,
            seed: frame_seed,
            title_assets: None,
        },
        1.0,
        &mut TimelineEvaluationDiagnostics::default(),
        &mut PreparedClipEffectResolver { program, lighting: FrameSceneLighting::default() },
    )?
    else {
        return Err(MondrianError::WorkflowStepFailed {
            step_id: "evaluate_clip_image".into(),
            reason: "Clip image produced no renderable visual element".into(),
        });
    };
    Ok(element)
}

#[allow(clippy::too_many_arguments)]
fn lower_flat_clip(
    ac: FlatActiveClip,
    endpoint: TimelineClipEndpointContext,
    source: &dyn RenderPlanSource,
    frame: VisualEvaluationFrame<'_>,
    opacity: f32,
    diagnostics: &mut TimelineEvaluationDiagnostics,
    effects: &mut dyn ClipEffectResolver,
) -> Result<Option<TimelineRenderPlanElement>> {
    let effect_graph = effects.evaluate(&ac)?;
    let effect_graph = effects.scene_lighting(&effect_graph, frame.time)?;
    let frame_seed = frame.seed;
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
    // Source-grid observations have the same ownership rule: grain sample
    // boxes and preview windows consume a fixed/clip-grid media source even
    // when their graph no longer reaches the ordinary Source edge. Projecting
    // such a Clip to transparent SolidColor would erase the only media
    // placement able to supply that source.
    // Adjustment keeps its distinct lower-stack blend semantics.
    let analysis = effects
        .prepared_program()
        .and_then(|program| program.clip_analysis_evidence(ac.clip_id));
    if analysis.is_none()
        && !matches!(&ac.content, ClipContent::AdjustmentLayer { .. })
        && !effects.requires_source_image(placement, &effect_graph)?
        && !effect_graph.uses_source_grid_observation()
        // A fixed original-frame calibration also owns media even when the
        // current picture has been replaced by a generator upstream.
        && effect_graph.grain_calibration_requests().next().is_none()
        && effect_graph.execution_envelope().aggregate().temporal_input
            == mondrian_effects::EffectTemporalInputExtent::CURRENT_FRAME
    {
        return Ok(Some(TimelineRenderPlanElement::SolidColor(
            TimelineSolidColorPlan {
                placement,
                color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
                opacity,
                blend_mode: ac.blend_mode,
                transform: ac.transform_matrix,
                effect_graph,
                frame_seed,
            },
        )));
    }
    Ok(Some(match ac.content {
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
            let time_base = source.source_time_base();
            let original_media_to_hide = title.timecode_original_media_to_hide()?;
            let media_sample = match title.timecode()? {
                Some(TitleTimecode {
                    source: TitleTimecodeSource::Media { reference }, ..
                }) => {
                    let sample = match reference {
                        VisualSourceReference::Clip { clip_id, retime } => {
                            source.sample_title_media_timecode(clip_id, frame.time, retime)?
                        }
                        VisualSourceReference::Unbound => None,
                        VisualSourceReference::Asset { .. }
                        | VisualSourceReference::Sequence { .. } => {
                            unreachable!("validated Timecode Title source is a Clip or unbound")
                        }
                    };
                    let Some(sample) = sample else {
                        diagnostics.skipped_unrenderable += 1;
                        return Ok(None);
                    };
                    Some(sample)
                }
                _ => None,
            };
            let mut title = if let Some(info) = title.clip_info()? {
                let Some(label) =
                    source.title_clip_info_at(frame.time, info, frame.title_assets)?
                else {
                    diagnostics.skipped_unrenderable += 1;
                    return Ok(None);
                };
                title.evaluate_clip_info_for_render(
                    ac.clip_time,
                    info,
                    label,
                    source.source_resolution(),
                )?
            } else if let Some(lines) = title.metadata_lines()? {
                let mut resolved = Vec::with_capacity(lines.len());
                for line in lines.into_iter().filter(|line| line.enabled) {
                    if let Some(label) = metadata_line_label(source, &frame, line)? {
                        resolved.push((line, label));
                    }
                }
                if resolved.is_empty() {
                    diagnostics.skipped_unrenderable += 1;
                    return Ok(None);
                }
                title.evaluate_metadata_for_render(
                    ac.clip_time,
                    resolved,
                    source.source_resolution(),
                )?
            } else {
                title.evaluate_for_render(
                    ac.clip_time,
                    frame.time,
                    mondrian_core::Rational::new(time_base.den, time_base.num),
                    source.source_timeline_display(),
                    media_sample,
                )?
            };
            if let Some(program) = effects.prepared_program() {
                title.vector_transform = program.title_geometry(placement, ac.clip_time)?;
            }
            TimelineRenderPlanElement::BasicTitle(TimelineBasicTitlePlan {
                placement,
                title,
                original_media_to_hide,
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
                analysis,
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
    }))
}

fn metadata_line_label(
    source: &dyn RenderPlanSource,
    frame: &VisualEvaluationFrame<'_>,
    line: TitleMetadataLine,
) -> Result<Option<String>> {
    let label = match line.field {
        TitleMetadataField::Clip(field) => {
            return Ok(source
                .title_clip_info_at(
                    frame.time,
                    TitleClipInfo {
                        field,
                        track_id: line.track_id,
                        position: line.position,
                    },
                    frame.title_assets,
                )?
                .map(str::to_owned));
        }
        TitleMetadataField::SequenceTimecode => {
            let grid = source.source_time_base();
            let rate = Rational::new(grid.den, grid.num);
            let display = source.source_timeline_display();
            let mode = match display.format {
                TimelineDisplayFormat::Timecode(mode) => mode,
                TimelineDisplayFormat::Frames => SmpteCountingMode::NonDropFrame,
            };
            line.format_timeline_time(rate, mode, display.timecode_start_frame, frame.time)
        }
        TitleMetadataField::SourceTimecode => {
            let Some(sample) = source.metadata_source_timecode_at(frame.time, line.track_id)?
            else {
                return Ok(None);
            };
            line.format_timecode(
                sample.reference.frame_rate(),
                sample.reference.mode(),
                sample.reference.start_frame(),
                sample.frame,
            )
        }
        TitleMetadataField::SoundTimecode => {
            let Some(assets) = frame.title_assets else {
                return Ok(None);
            };
            let Some(sample) =
                source.metadata_sound_timecode_at(frame.time, line.track_id, assets)?
            else {
                return Ok(None);
            };
            let grid = source.source_time_base();
            let rate = Rational::new(grid.den, grid.num);
            let mode = match source.source_timeline_display().format {
                TimelineDisplayFormat::Timecode(mode) => mode,
                TimelineDisplayFormat::Frames => SmpteCountingMode::NonDropFrame,
            };
            line.format_sound_timecode(sample.recording, sample.source, rate, mode)
        }
    };
    label.map(Some).map_err(|error| MondrianError::WorkflowStepFailed {
        step_id: "metadata_burn_in".to_owned(),
        reason: error.to_string(),
    })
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
    fn auxiliary_clip_plan_retains_source_processing_and_retimed_media() {
        use mondrian_effects::{EffectExecutionSessionConfig, EffectType};

        let mut sequence = Sequence::new("retimed auxiliary Clip");
        let grid = sequence.time_base();
        let source_asset = AssetId::new();
        let mut source = Clip::new(source_asset, tt(2, grid), tt(5, grid)).unwrap();
        source.set_source_origin(tt(11, grid)).unwrap();
        source
            .add_effect_node(mondrian_effects::instantiate_effect_node(EffectType::Fill).unwrap());
        let source_id = source.id;
        sequence.video_tracks[0].add_clip(source).unwrap();
        let consumer = Clip::new(AssetId::new(), tt(0, grid), tt(30, grid)).unwrap();
        let placement = TimelineClipExecutionRef {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            clip_id: consumer.id,
            clip_time: tt(9, grid),
            endpoint: TimelineClipEndpointContext::Ordinary,
        };
        sequence.video_tracks[1].add_clip(consumer).unwrap();
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        let mut session = EffectExecutionSession::new(EffectExecutionSessionConfig::default());
        let retime = VisualSourceRetime { time_offset: tt(-5, grid), ..Default::default() };
        let prepared =
            prepare_auxiliary_clip_source(&program, placement, source_id, retime, &mut session)
                .unwrap();
        assert_eq!(prepared.time.requested_time, tt(4, grid));
        assert_eq!(prepared.placement.clip_id, source_id);
        let Some(TimelineRenderPlanElement::Media(media)) = prepared.element else {
            panic!("expected a prepared source media Clip");
        };
        assert_eq!(media.placement, prepared.placement);
        assert_eq!(media.asset_id, source_asset);
        assert_eq!(media.frame_seed, 4);
        assert_eq!(media.source_sample.time(), tt(13, grid));
        assert!(!media.effect_graph.graph().is_identity());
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
    fn vector_motion_stays_in_title_geometry_on_preview_and_export() {
        use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};
        let mut sequence = Sequence::new("Vector group");
        sequence.settings.resolution = Resolution { width: 640, height: 360 };
        let tb = sequence.time_base();
        let mut title = Clip::new_basic_title("Animated", "Sans", tt(10, tb), tt(24, tb)).unwrap();
        title.set_source_origin(tt(100, tb)).unwrap();
        let mut motion = EffectNode::with_defaults(EffectType::VectorMotion);
        for (t, v) in [(0, 100.), (20, 200.)] {
            motion
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: EffectType::VectorMotion.property_path("scale"),
                    keyframe: Keyframe::linear(tt(t, tb), PropertyValue::Float(v)),
                })
                .unwrap();
        }
        title.add_effect_node(motion);
        sequence.video_tracks[0].add_clip(title).unwrap();
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        for request in [
            TimelineEvaluationRequest::preview(fp(20, tb), 0.25),
            TimelineEvaluationRequest::export(fp(20, tb)),
        ] {
            let plan = evaluate_prepared_visual_program(&program, request).unwrap();
            let [TimelineRenderPlanElement::BasicTitle(title)] = plan.elements.as_slice() else {
                panic!("expected an editable title")
            };
            assert_eq!(
                title.title.vector_transform.coefficients(),
                [1.5, 0., -160., 0., 1.5, -90.]
            );
            assert!(title.effect_graph.graph().is_identity());
        }
    }

    #[test]
    fn vector_motion_blocks_saved_non_title_and_late_geometry() {
        use mondrian_effects::{EffectNode, EffectNodeExt, EffectType};
        for (mut clip, expected) in [
            (
                Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
                "editable title geometry",
            ),
            (
                Clip::new_basic_title("Title", "Sans", TimelineTime::ZERO, TimelineTime::ONE)
                    .unwrap(),
                "precede raster effects",
            ),
        ] {
            let mut sequence = Sequence::new("Invalid vector stack");
            if clip.is_basic_title() {
                clip.add_effect_node(EffectNode::with_defaults(EffectType::Sharpen));
            }
            clip.add_effect_node(EffectNode::with_defaults(EffectType::VectorMotion));
            sequence.video_tracks[0].add_clip(clip).unwrap();
            let program = PreparedVisualProgram::prepare(&sequence).unwrap();
            assert_eq!(program.diagnostics().blocked_clips, 1);
            let failure = evaluate_prepared_visual_program(
                &program,
                TimelineEvaluationRequest::export(fp(0, sequence.time_base())),
            )
            .unwrap_err();
            assert!(failure.to_string().contains(expected), "{failure}");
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
    fn metadata_burn_in_resolves_each_line_on_its_own_track_and_clock() {
        use mondrian_core::timeline_data::EditorialSourceIdentity;
        use mondrian_core::{SmpteTimecodeReference, TITLE_METADATA_LINE_PATHS};

        let mut sequence = Sequence::new("Metadata line sources");
        sequence.settings.frame_rate = Rational::FPS_24;
        let grid = sequence.time_base();
        let mut media = Clip::new(AssetId::new(), tt(0, grid), tt(10, grid)).unwrap();
        media.label = Some("Camera edit".into());
        media.media_interpretation_mut().unwrap().editorial_source = Some(
            EditorialSourceIdentity::new(
                None,
                Some(
                    SmpteTimecodeReference::new(
                        Rational::FPS_25,
                        SmpteCountingMode::NonDropFrame,
                        24,
                    )
                    .unwrap(),
                ),
                None,
            )
            .unwrap(),
        );
        sequence.video_tracks[0].add_clip(media).unwrap();
        let track_id = sequence.video_tracks[0].id;
        let mut title =
            Clip::new_metadata_burn_in_title("Segoe UI", tt(0, grid), tt(10, grid)).unwrap();
        let [first, second, third, fourth, ..] = TITLE_METADATA_LINE_PATHS;
        for (path, value) in [
            (first.offset, PropertyValue::Int(5)),
            (second.enabled, PropertyValue::Bool(true)),
            (second.field, PropertyValue::Enum("source_timecode".into())),
            (second.track, PropertyValue::Text(track_id.to_string())),
            (third.enabled, PropertyValue::Bool(true)),
            (third.field, PropertyValue::Enum("clip_name".into())),
            (third.track, PropertyValue::Text(track_id.to_string())),
            (third.scale, PropertyValue::Float(200.0)),
            (fourth.enabled, PropertyValue::Bool(true)),
            (fourth.field, PropertyValue::Enum("file_name".into())),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.into(),
                    value,
                })
                .unwrap();
        }
        sequence.video_tracks[1].add_clip(title).unwrap();
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        let plan = evaluate_prepared_visual_program(
            &prepared,
            TimelineEvaluationRequest::export(fp(1, grid)),
        )
        .unwrap();
        let Some(TimelineRenderPlanElement::BasicTitle(title)) = plan.elements.last() else {
            panic!("expected populated metadata lines");
        };
        let lines = &title.title.positioned_lines;
        assert_eq!(
            lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(),
            ["00:00:00:06", "00:00:01:00", "Camera edit"]
        );
        assert_eq!(
            lines.iter().map(|line| line.font_size).collect::<Vec<_>>(),
            [15.0, 15.0, 30.0]
        );
        assert_ne!(lines[1].anchor, lines[2].anchor);
    }

    #[test]
    fn metadata_burn_in_stream_fields_observe_track_cuts_and_skip_absent_evidence() {
        use mondrian_core::{TitleAssetNames, TITLE_METADATA_LINE_PATHS};
        let mut sequence = Sequence::new("Metadata track cuts");
        let grid = sequence.time_base();
        let track = sequence.video_tracks[0].id;
        let mut assets = HashMap::new();
        for (start, codec, grid_label) in [
            (0, Some("AV1"), Some("1080 x 1920")),
            (2, None, Some("720 x 480")),
            (4, None, None),
        ] {
            let id = AssetId::new();
            let mut names = TitleAssetNames::from_source(None, std::path::Path::new("source.mov"));
            names.video_codec = codec.map(str::to_owned);
            names.encoded_resolution = grid_label.map(str::to_owned);
            if start == 2 {
                names.production.scene = Some("12B".to_owned().try_into().unwrap());
                names.production.reel = Some("A007".to_owned().try_into().unwrap());
            }
            assets.insert(id, names);
            sequence.video_tracks[0]
                .add_clip(Clip::new(id, tt(start, grid), tt(2, grid)).unwrap())
                .unwrap();
        }
        let decoy = AssetId::new();
        let mut names = TitleAssetNames::from_source(None, std::path::Path::new("other.mov"));
        names.video_codec = Some("VP9".to_owned());
        assets.insert(decoy, names);
        sequence.video_tracks[1]
            .add_clip(Clip::new(decoy, tt(0, grid), tt(6, grid)).unwrap())
            .unwrap();

        let mut title = Clip::new_metadata_burn_in_title(
            mondrian_core::default_basic_title_font_family(),
            tt(0, grid),
            tt(6, grid),
        )
        .unwrap();
        for (paths, field) in TITLE_METADATA_LINE_PATHS.into_iter().zip([
            "video_codec",
            "encoded_resolution",
            "scene",
            "reel_name",
        ]) {
            for (path, value) in [
                (paths.enabled, PropertyValue::Bool(true)),
                (paths.field, PropertyValue::Enum(field.into())),
                (paths.track, PropertyValue::Text(track.to_string())),
            ] {
                title
                    .apply_property_mutation(PropertyMutation::SetStaticValue {
                        path: path.into(),
                        value,
                    })
                    .unwrap();
            }
        }
        sequence.video_tracks[2].add_clip(title).unwrap();
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        let mut session = EffectExecutionSession::default();
        for (frame, expected) in [
            (1, vec!["AV1", "1080 x 1920"]),
            (2, vec!["720 x 480", "12B", "A007"]),
            (4, vec![]),
            (0, vec!["AV1", "1080 x 1920"]),
        ] {
            let plan = evaluate_prepared_visual_program_with_title_assets(
                &prepared,
                TimelineEvaluationRequest::export(fp(frame, grid)),
                &mut session,
                Some(&assets),
            )
            .unwrap();
            let actual: Vec<_> = plan
                .elements
                .iter()
                .filter_map(|item| {
                    let TimelineRenderPlanElement::BasicTitle(layer) = item else {
                        return None;
                    };
                    Some(&layer.title.positioned_lines)
                })
                .flatten()
                .map(|line| line.text.as_str())
                .collect();
            assert_eq!(actual, expected, "frame {frame}");
        }
    }

    #[test]
    fn sound_timecode_follows_the_selected_audio_track_and_half_open_component_cut() {
        use mondrian_core::{
            AudioSourceComponentId, AudioSourceTimecode, TitleAssetNames, TITLE_METADATA_LINE_PATHS,
        };
        let mut sequence = Sequence::new("Sound clock cuts");
        sequence.settings.frame_rate = Rational::FPS_25;
        let time_base = sequence.time_base();
        let asset = AssetId::new();
        let a1 = sequence.audio_tracks[0].id;
        let a2 = sequence.add_audio_track();
        let first_id = AudioSourceComponentId::primary();
        let second_id = AudioSourceComponentId::new();
        for (track, start, end, id) in [
            (a1, 0, 6, first_id),
            (a2, 0, 3, first_id),
            (a2, 3, 6, second_id),
        ] {
            let mut clip =
                Clip::new(asset, tt(start, time_base), tt(end - start, time_base)).unwrap();
            clip.set_source_origin(tt(1, time_base)).unwrap();
            sequence.add_media_audio_clip(track, clip, id).unwrap();
        }
        let mut title =
            Clip::new_metadata_burn_in_title("Segoe UI", tt(0, time_base), tt(8, time_base))
                .unwrap();
        let first = TITLE_METADATA_LINE_PATHS[0];
        for (path, value) in [
            (first.field, PropertyValue::Enum("sound_timecode".into())),
            (first.track, PropertyValue::Text(a2.to_string())),
            (first.format, PropertyValue::Enum("frames".into())),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.into(),
                    value,
                })
                .unwrap();
        }
        sequence.video_tracks[0].add_clip(title).unwrap();
        let mut labels = TitleAssetNames::from_source(None, std::path::Path::new("sound.wav"));
        for (id, seconds) in [(first_id, 10), (second_id, 20)] {
            labels.sound_timecodes.insert(
                id,
                AudioSourceTimecode::from_sample_count(seconds * 48_000, 48_000, None).unwrap(),
            );
        }
        let names = HashMap::from([(asset, labels)]);
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        for (frame, expected) in [(2, Some("253")), (3, Some("501")), (6, None)] {
            let plan = evaluate_prepared_visual_program_with_title_assets(
                &prepared,
                TimelineEvaluationRequest::export(fp(frame, time_base)),
                &mut EffectExecutionSession::default(),
                Some(&names),
            )
            .unwrap();
            let label = plan.elements.iter().find_map(|element| {
                let TimelineRenderPlanElement::BasicTitle(title) = element else {
                    return None;
                };
                Some(title.title.positioned_lines[0].text.as_str())
            });
            assert_eq!(label, expected, "timecode at frame {frame}");
        }
        let mut stale = sequence.clone();
        stale.audio_track_mut(a2).unwrap().clips[1].audio_components[0].enabled = false;
        assert_ne!(
            crate::prepared_visual_program::prepared_visual_author_fingerprint(&stale).unwrap(),
            prepared.visual_author_fingerprint(),
        );
    }

    #[test]
    fn clip_info_title_projects_distinct_asset_and_file_names_from_the_frozen_host() {
        use mondrian_core::{BasicTitle, TitleAssetNames};

        let mut sequence = Sequence::new("Independent asset labels");
        let grid = sequence.time_base();
        let asset_id = AssetId::new();
        let mut picture = Clip::new(asset_id, tt(0, grid), tt(10, grid)).unwrap();
        picture.label = Some("Timeline name".to_owned());
        sequence.video_tracks[0].add_clip(picture).unwrap();
        let mut title = Clip::new_clip_info_title("Segoe UI", tt(0, grid), tt(10, grid)).unwrap();
        let names = HashMap::from([(
            asset_id,
            TitleAssetNames::from_source(
                Some("Library name"),
                std::path::Path::new("original/camera.mov"),
            ),
        )]);
        for (mode, expected) in [
            ("clip_name", "Timeline name"),
            ("asset_name", "Library name"),
            ("file_name", "camera.mov"),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: BasicTitle::CLIP_INFO_FIELD_PATH.to_owned(),
                    value: PropertyValue::Enum(mode.to_owned()),
                })
                .unwrap();
            sequence.video_tracks[1].clips = vec![title.clone()].into();
            let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
            let request = TimelineEvaluationRequest::export(fp(0, grid));
            let plan = evaluate_prepared_visual_program_with_title_assets(
                &prepared,
                request,
                &mut EffectExecutionSession::default(),
                Some(&names),
            )
            .unwrap();
            let Some(TimelineRenderPlanElement::BasicTitle(title)) = plan.elements.last() else {
                panic!("expected a Clip Info Title with host metadata");
            };
            assert_eq!(title.title.text, expected);
            if mode != "clip_name" {
                let plan = evaluate_prepared_visual_program(&prepared, request).unwrap();
                assert_eq!(plan.elements.len(), 1);
                assert_eq!(plan.diagnostics.skipped_unrenderable, 1);
            }
        }
    }

    #[test]
    fn clip_info_title_follows_the_edit_cut_and_stable_track_identity() {
        use mondrian_core::timeline_data::EditorialSourceIdentity;
        use mondrian_core::{BasicTitle, TimelineTimeRange};

        let mut sequence = Sequence::new("Clip info cut");
        sequence.settings.resolution = Resolution { width: 400, height: 100 };
        let grid = sequence.time_base();
        let asset_id = AssetId::new();
        let make_source = |start, label: &str, reel: &str| {
            let mut clip = Clip::new(asset_id, tt(start, grid), tt(8, grid)).unwrap();
            clip.set_source_origin(tt(10, grid)).unwrap();
            clip.label = Some(label.to_owned());
            clip.media_interpretation_mut().unwrap().editorial_source =
                Some(EditorialSourceIdentity::new(Some(reel.to_owned()), None, None).unwrap());
            clip
        };
        let left = make_source(0, "Opening", "REEL-A");
        let right = make_source(8, "Detail", "REEL-B");
        let (left_id, right_id) = (left.id, right.id);
        sequence.video_tracks[0].add_clip(left).unwrap();
        sequence.video_tracks[0].add_clip(right).unwrap();
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(tt(6, grid), tt(4, grid)).unwrap(),
        ));
        sequence.video_tracks[1].add_clip(make_source(0, "Upper", "REEL-C")).unwrap();
        let source_track = sequence.video_tracks[0].id;
        let mut title = Clip::new_clip_info_title("Segoe UI", tt(0, grid), tt(16, grid)).unwrap();
        let title_id = title.id;
        let set = |title: &mut Clip, path: &str, value| {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.into(),
                    value,
                })
                .unwrap();
        };
        set(
            &mut title,
            BasicTitle::CLIP_INFO_TRACK_PATH,
            PropertyValue::Text(source_track.to_string()),
        );
        sequence.video_tracks[2].add_clip(title).unwrap();

        let label = |elements: Vec<TimelineRenderPlanElement>| {
            elements.into_iter().find_map(|item| {
                let TimelineRenderPlanElement::BasicTitle(title) = item else {
                    return None;
                };
                assert_eq!(title.title.font_size, 120.0);
                assert_eq!(title.title.appearance.opacity, 0.4);
                assert_eq!(title.title.layout_anchor, Some([200.0, 88.0]));
                Some(title.title.text)
            })
        };
        let evaluate = |sequence: &Sequence, frame| {
            let prepared = PreparedVisualProgram::prepare(sequence).unwrap();
            let result = evaluate_prepared_visual_program(
                &prepared,
                TimelineEvaluationRequest::export(fp(frame, grid)),
            )
            .unwrap();
            let expected = label(analysis_elements(sequence, frame));
            let actual = label(result.elements);
            assert_eq!(actual, expected);
            actual
        };
        assert_eq!(evaluate(&sequence, 7).as_deref(), Some("Opening"));
        assert_eq!(evaluate(&sequence, 8).as_deref(), Some("Detail"));

        let frozen = PreparedVisualProgram::prepare(&sequence).unwrap();
        sequence.find_clip_mut(right_id).unwrap().label = Some("Renamed".to_owned());
        sequence.video_tracks.swap(0, 1);
        assert_eq!(evaluate(&sequence, 8).as_deref(), Some("Renamed"));
        let result = evaluate_prepared_visual_program(
            &frozen,
            TimelineEvaluationRequest::export(fp(8, grid)),
        )
        .unwrap();
        assert_eq!(label(result.elements).as_deref(), Some("Detail"));

        let mut duplicated = sequence.clone();
        duplicated.fork_author_identities_for_sequence_duplicate();
        assert_eq!(evaluate(&duplicated, 8).as_deref(), Some("Renamed"));

        set(
            sequence.find_clip_mut(title_id).unwrap(),
            BasicTitle::CLIP_INFO_FIELD_PATH,
            PropertyValue::Enum("reel_name".to_owned()),
        );
        assert_eq!(evaluate(&sequence, 8).as_deref(), Some("REEL-B"));
        sequence.video_tracks[1].is_visible = false;
        assert_eq!(evaluate(&sequence, 7), None);
        set(
            sequence.find_clip_mut(title_id).unwrap(),
            BasicTitle::CLIP_INFO_TRACK_PATH,
            PropertyValue::Text(String::new()),
        );
        assert_eq!(evaluate(&sequence, 7).as_deref(), Some("REEL-C"));
        assert_eq!(evaluate(&sequence, 10), None);
    }

    #[test]
    fn numbers_title_uses_the_same_authored_frame_before_and_after_split() {
        use mondrian_core::{BasicTitle, TimelineDisplaySettings};
        use mondrian_timeline::{apply_split_edit, SplitEditRequest};

        let mut sequence = Sequence::new("Numbers author time");
        sequence.settings.frame_rate = Rational::FPS_24;
        sequence.settings.timeline_display = TimelineDisplaySettings::frames(5000);
        let grid = sequence.time_base();
        let mut title = Clip::new_numbers_title("Segoe UI", tt(24, grid), tt(8, grid)).unwrap();
        title
            .set_constant_source_time_map(tt(10, grid), TimeScale::NEGATIVE_ONE)
            .unwrap();
        for (path, value) in [
            (
                BasicTitle::NUMBERS_START_PATH,
                PropertyValue::Double(10.125),
            ),
            (BasicTitle::NUMBERS_STEP_PATH, PropertyValue::Double(0.125)),
            (BasicTitle::NUMBERS_DECIMALS_PATH, PropertyValue::Int(3)),
            (
                BasicTitle::HORIZONTAL_ALIGN_PATH,
                PropertyValue::Enum("right".to_owned()),
            ),
        ] {
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: path.to_owned(),
                    value,
                })
                .unwrap();
        }
        let id = title.id;
        sequence.video_tracks[0].add_clip(title).unwrap();
        let before = PreparedVisualProgram::prepare(&sequence).unwrap();
        let split = apply_split_edit(
            &mut sequence,
            &SplitEditRequest { clip_id: id, at: tt(28, grid) },
        )
        .unwrap();
        let after = PreparedVisualProgram::prepare(&sequence).unwrap();

        for (frame, expected) in [
            (24, "10.125"),
            (27, "10.500"),
            (28, "10.625"),
            (31, "11.000"),
        ] {
            for (program, expected_id) in [
                (&before, id),
                (&after, if frame < 28 { id } else { split.right_clip_id }),
            ] {
                let plan = evaluate_prepared_visual_program(
                    program,
                    TimelineEvaluationRequest::export(fp(frame, grid)),
                )
                .unwrap();
                let [TimelineRenderPlanElement::BasicTitle(title)] = plan.elements.as_slice()
                else {
                    panic!("expected one Numbers Title");
                };
                assert_eq!(title.placement.clip_id, expected_id);
                assert_eq!(title.title.text, expected);
                assert_eq!(title.title.font_size, 72.0);
                assert_eq!(
                    title.title.horizontal_align,
                    mondrian_core::BasicTitleHorizontalAlign::Right
                );
            }
        }
    }

    #[test]
    fn timecode_title_plan_uses_frozen_sequence_and_clip_clocks() {
        use mondrian_core::{
            TimelineDisplaySettings, TitleTimecode, TitleTimecodeFormat, TitleTimecodeSource,
        };

        let mut sequence = Sequence::new("timecode title owner");
        sequence.settings.timeline_display = TimelineDisplaySettings::frames(1000);
        let grid = sequence.time_base();
        let at = tt(10, grid);
        let mut custom = Clip::new_timecode_title(
            TitleTimecode {
                format: TitleTimecodeFormat::Frames,
                source: TitleTimecodeSource::Custom {
                    frames_per_second: 24,
                    drop_frame: false,
                    start_frame: -2,
                },
                position: [40.0, 50.0],
            },
            "Segoe UI",
            at,
            tt(20, grid),
        )
        .unwrap();
        custom.clip_time_in = TimelineTime::new(1, 1).unwrap();
        custom.set_source_origin(TimelineTime::new(12, 1).unwrap()).unwrap();
        let owner = Clip::new_timecode_title(
            TitleTimecode {
                format: TitleTimecodeFormat::Frames,
                ..TitleTimecode::default()
            },
            "Segoe UI",
            at,
            tt(20, grid),
        )
        .unwrap();
        sequence.video_tracks[0].add_clip(owner).unwrap();
        sequence.video_tracks[1].add_clip(custom).unwrap();
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        sequence.settings.timeline_display = TimelineDisplaySettings::frames(9999);

        for request in [
            TimelineEvaluationRequest::preview(fp(10, grid), 0.5),
            TimelineEvaluationRequest::export(fp(10, grid)),
        ] {
            let plan = evaluate_prepared_visual_program(&prepared, request).unwrap();
            let titles: Vec<_> = plan
                .elements
                .iter()
                .map(|element| {
                    let TimelineRenderPlanElement::BasicTitle(title) = element else {
                        panic!("test contains only Timecode Titles");
                    };
                    (title.title.text.as_str(), title.title.layout_anchor)
                })
                .collect();
            assert_eq!(
                titles,
                [("1010", Some([25.6, 25.6])), ("22", Some([40.0, 50.0]))]
            );
        }

        let plan = evaluate_prepared_visual_program(
            &prepared,
            TimelineEvaluationRequest::export(fp(15, grid)),
        )
        .unwrap();
        let TimelineRenderPlanElement::BasicTitle(owner) = &plan.elements[0] else {
            panic!("expected timecode title")
        };
        assert_eq!(owner.title.text, "1015");
    }

    #[test]
    fn timecode_title_samples_exact_editorial_media_placement() {
        use mondrian_core::timeline_data::EditorialSourceIdentity;
        use mondrian_core::{
            SmpteCountingMode, SmpteTimecodeReference, TitleTimecodeFormat, VisualSourceBoundary,
        };

        let mut sequence = Sequence::new("media timecode");
        sequence.settings.frame_rate = Rational::FPS_24;
        let grid = sequence.time_base();
        let asset_id = AssetId::new();
        let mut add_media = |start_frame, origin, scale, rate_override| {
            let mut clip = Clip::new(asset_id, tt(0, grid), tt(8, grid)).unwrap();
            clip.is_disabled = true;
            clip.set_constant_source_time_map(tt(origin, grid), scale).unwrap();
            let interpretation = clip.media_interpretation_mut().unwrap();
            interpretation.editorial_source = Some(
                EditorialSourceIdentity::new(
                    None,
                    Some(
                        SmpteTimecodeReference::new(
                            Rational::FPS_24,
                            SmpteCountingMode::NonDropFrame,
                            start_frame,
                        )
                        .unwrap(),
                    ),
                    None,
                )
                .unwrap(),
            );
            interpretation.frame_rate_override = rate_override;
            let id = clip.id;
            sequence.add_video_track();
            sequence.video_tracks.last_mut().unwrap().add_clip(clip).unwrap();
            id
        };
        let forward = add_media(100, 2, TimeScale::new(3, 2).unwrap(), None);
        let reverse = add_media(200, 8, TimeScale::NEGATIVE_ONE, None);
        let held = add_media(
            300,
            5,
            TimeScale::new(0, 1).unwrap(),
            Some(Rational::new(12, 1)),
        );
        let mut add_title = |clip_id, mode| {
            let title = Clip::new_timecode_title(
                TitleTimecode {
                    format: TitleTimecodeFormat::Frames,
                    source: TitleTimecodeSource::Media {
                        reference: VisualSourceReference::Clip {
                            clip_id,
                            retime: VisualSourceRetime { mode, ..VisualSourceRetime::default() },
                        },
                    },
                    ..TitleTimecode::default()
                },
                "Segoe UI",
                TimelineTime::ZERO,
                tt(12, grid),
            )
            .unwrap();
            let id = title.id;
            sequence.add_video_track();
            sequence.video_tracks.last_mut().unwrap().add_clip(title).unwrap();
            id
        };
        let first_title = add_title(forward, VisualSourceBoundary::Transparent);
        add_title(reverse, VisualSourceBoundary::Clamp);
        add_title(held, VisualSourceBoundary::Hold);

        let labels = |elements: Vec<TimelineRenderPlanElement>| {
            elements
                .into_iter()
                .map(|element| match element {
                    TimelineRenderPlanElement::BasicTitle(title) => title.title.text,
                    _ => panic!("disabled media must only contribute metadata"),
                })
                .collect::<Vec<_>>()
        };
        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        let mut duplicated = sequence.clone();
        duplicated.fork_author_identities_for_sequence_duplicate();
        for (frame, expected) in [
            (0, &["102", "207", "304"][..]),
            (1, &["103", "206", "304"]),
            (8, &["200", "304"]),
        ] {
            let position = fp(frame, grid);
            assert_eq!(labels(analysis_elements(&sequence, frame)), expected);
            assert_eq!(labels(analysis_elements(&duplicated, frame)), expected);
            assert_eq!(
                labels(
                    evaluate_prepared_visual_program(
                        &prepared,
                        TimelineEvaluationRequest::export(position),
                    )
                    .unwrap()
                    .elements
                ),
                expected
            );
        }

        sequence
            .video_tracks
            .iter_mut()
            .for_each(|track| track.clips.retain(|clip| clip.id != forward));
        let error = evaluate_timeline_render_plan(
            &sequence,
            TimelineEvaluationRequest::analysis(fp(1, grid)),
        )
        .unwrap_err();
        assert!(error.to_string().contains(&forward.to_string()));
        assert!(sequence.find_clip(first_title).is_some());
    }

    #[test]
    fn timecode_title_original_switch_only_changes_the_bound_picture() {
        use mondrian_core::BasicTitle;

        let mut sequence = Sequence::new("timecode original picture");
        let grid = sequence.time_base();
        let asset = AssetId::new();
        let bound = Clip::new(asset, tt(0, grid), tt(10, grid)).unwrap();
        let next = Clip::new(asset, tt(10, grid), tt(10, grid)).unwrap();
        let unaffected = Clip::new(asset, tt(0, grid), tt(20, grid)).unwrap();
        let (bound_id, next_id, unaffected_id) = (bound.id, next.id, unaffected.id);
        sequence.video_tracks[0].add_clip(bound).unwrap();
        sequence.video_tracks[0].add_clip(next).unwrap();
        sequence.video_tracks[1].add_clip(unaffected).unwrap();
        sequence.video_transitions.push(VideoTransition::cross_dissolve(
            bound_id,
            next_id,
            mondrian_core::TimelineTimeRange::new(tt(8, grid), tt(4, grid)).unwrap(),
        ));

        let mut title = Clip::new_timecode_title(
            TitleTimecode::default(),
            "Segoe UI",
            tt(0, grid),
            tt(20, grid),
        )
        .unwrap();
        let title_id = title.id;
        let set = |clip: &mut Clip, path: &str, value| {
            clip.apply_property_mutation(PropertyMutation::SetStaticValue {
                path: path.to_owned(),
                value,
            })
            .unwrap();
        };
        set(
            &mut title,
            BasicTitle::TIMECODE_MEDIA_CLIP_PATH,
            PropertyValue::VisualSource(VisualSourceReference::Clip {
                clip_id: bound_id,
                retime: VisualSourceRetime::default(),
            }),
        );
        sequence.add_video_track();
        sequence.video_tracks.last_mut().unwrap().add_clip(title).unwrap();
        assert_eq!(analysis_elements(&sequence, 7).len(), 3);

        set(
            sequence.find_clip_mut(title_id).unwrap(),
            BasicTitle::TIMECODE_COMPOSITE_ORIGINAL_PATH,
            PropertyValue::Bool(false),
        );
        let before_cut = analysis_elements(&sequence, 7);
        let [TimelineRenderPlanElement::Media(unaffected), TimelineRenderPlanElement::BasicTitle(_)] =
            before_cut.as_slice()
        else {
            panic!("only the bound media placement should be excluded");
        };
        assert_eq!(unaffected.placement.clip_id, unaffected_id);

        let prepared = PreparedVisualProgram::prepare(&sequence).unwrap();
        let transition_frame = evaluate_prepared_visual_program(
            &prepared,
            TimelineEvaluationRequest::export(fp(10, grid)),
        )
        .unwrap();
        let TimelineRenderPlanElement::CrossDissolve(transition) = &transition_frame.elements[0]
        else {
            panic!("transition should remain in the ordered plan");
        };
        assert!(matches!(
            transition.left,
            TimelineTransitionInputPlan::Transparent
        ));
        let TimelineTransitionInputPlan::Media(next) = &transition.right else {
            panic!("the other endpoint remains visible");
        };
        assert_eq!((next.placement.clip_id, next.opacity), (next_id, 1.0));

        let mut title = sequence.video_tracks.last_mut().unwrap().remove_clip(title_id).unwrap();
        title.position = tt(10, grid);
        sequence.video_tracks[0].remove_clip(next_id).unwrap();
        sequence.video_tracks[0].add_clip(title).unwrap();
        sequence.video_transitions[0].right = title_id;
        let direct_dissolve = analysis_elements(&sequence, 10);
        let TimelineRenderPlanElement::CrossDissolve(transition) = &direct_dissolve[0] else {
            panic!("expected direct dissolve between the media and its timecode title");
        };
        let TimelineTransitionInputPlan::Media(bound) = &transition.left else {
            panic!("media in the same transition should keep its normal crossfade");
        };
        assert_eq!(
            (bound.placement.clip_id, bound.opacity, transition.progress),
            (bound_id, 1.0, 0.5)
        );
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
    fn glass_preview_and_export_freeze_the_same_lights_at_the_exact_frame() {
        use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe};
        use mondrian_effects::{instantiate_effect_node, EffectType};
        use mondrian_timeline::scene_light::{SceneLight, SceneLightParameter, SceneLightSample};

        let mut seq = Sequence::new("Glass lighting");
        let tb = seq.time_base();
        let mut clip =
            Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(2, tb), tt(20, tb)).unwrap();
        let mut glass = instantiate_effect_node(EffectType::Glass).unwrap();
        glass
            .set_static_value_by_parameter(
                &EffectType::Glass.parameter_id("lighting").unwrap(),
                PropertyValue::Enum("composition".to_owned()),
            )
            .unwrap();
        clip.add_effect_node(glass);
        seq.video_tracks[0].add_clip(clip).unwrap();
        let mut light = SceneLight::new("Key", SceneLightSample::default());
        let intensity = SceneLightParameter::Intensity;
        let mut curve = ExactAutomationCurve::new(intensity.parameter_id(), 100.0).unwrap();
        curve.set_keyframe(ExactAutomationKeyframe::linear(tt(2, tb), 20.0)).unwrap();
        curve.set_keyframe(ExactAutomationKeyframe::linear(tt(12, tb), 140.0)).unwrap();
        light.automation.insert(intensity, curve);
        seq.scene_lights.push(light);
        let program = PreparedVisualProgram::prepare(&seq).unwrap();
        let mut session = EffectExecutionSession::default();
        let mut evaluate = |program: &PreparedVisualProgram, request| {
            let plan =
                evaluate_prepared_visual_program_with_session(program, request, &mut session)
                    .unwrap();
            let [TimelineRenderPlanElement::SolidColor(layer)] = plan.elements.as_slice() else {
                panic!("expected one Glass layer");
            };
            layer.effect_graph.semantic_fingerprint()
        };
        let first = evaluate(
            &program,
            TimelineEvaluationRequest::preview(fp(3, tb), 0.25),
        );
        let later = evaluate(
            &program,
            TimelineEvaluationRequest::preview(fp(11, tb), 0.5),
        );
        assert_ne!(first, later);
        assert_eq!(
            later,
            evaluate(&program, TimelineEvaluationRequest::export(fp(11, tb)))
        );
        assert_eq!(
            first,
            evaluate(&program, TimelineEvaluationRequest::preview(fp(3, tb), 1.0))
        );

        seq.scene_lights[0].name = "Renamed key".to_owned();
        let renamed = PreparedVisualProgram::prepare(&seq).unwrap();
        assert_eq!(
            first,
            evaluate(&renamed, TimelineEvaluationRequest::export(fp(3, tb)))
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
                &kind.parameter_id("master_exposure").unwrap(),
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
    enum RenderPlanSemanticElement<'a> {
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
            title: &'a EvaluatedBasicTitle,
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
            left: RenderPlanSemanticTransitionInput<'a>,
            right: RenderPlanSemanticTransitionInput<'a>,
            progress: f64,
        },
        TimelineGrade {
            graph_signature: u64,
            frame_seed: i64,
        },
    }

    #[derive(Debug, PartialEq)]
    enum RenderPlanSemanticTransitionInput<'a> {
        Transparent,
        Media {
            asset_id: AssetId,
            source_time: TimelineTime,
        },
        SolidColor {
            color: Color,
        },
        BasicTitle {
            title: &'a EvaluatedBasicTitle,
        },
        NestedSequence {
            sequence_id: SequenceId,
            source_time: TimelineTime,
        },
    }

    fn preview_semantic_signature(plan: &TimelineRenderPlan) -> Vec<RenderPlanSemanticElement<'_>> {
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
                        title: &title.title,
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
    ) -> RenderPlanSemanticTransitionInput<'_> {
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
                RenderPlanSemanticTransitionInput::BasicTitle { title: &title.title }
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

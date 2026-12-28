//! UI-independent materialization of prepared Viewer Timeline execution.
//!
//! The renderer-owned [`PreparedVisualFrameClosure`] is the sole authority for
//! nested source-time projection, lookup, cycle/depth validation, child canvas
//! and color context, Transition endpoints, temporal samples, and instance
//! paths. This Module only materializes those prepared nodes into working-space
//! pixels, resolved Viewer elements, pending/unavailable outcomes, and stable
//! cache identity. A caller supplies immutable Sequence snapshots only to the
//! Program/closure preparation Seam plus narrow media/title Adapters;
//! materialization consumes the closure and cannot reopen author state.

use std::cell::RefCell;
use std::collections::{hash_map::Entry, HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use mondrian_core::timeline_data::{AlphaInterpretation, TimelineClipExecutionRef};
use mondrian_core::types::{AssetId, ColorSpace, SequenceId};
use mondrian_core::VisualSourceReference;
use mondrian_core::{ExecutionCancellationToken, FramePosition, Resolution, WorkingRgbaF32Frame};
use mondrian_effects::{
    CompiledEffectGraph, EffectFrameExtent, EffectFrameTileF32, EffectGraphExecutionBudget,
    EffectTemporalSourceIdentity, PreparedTemporalFrameSet,
};
use mondrian_playback::{FramePresentationQuality, PreviewResolutionScale};
use mondrian_render_cache::{TimelineRenderCacheFormat, TimelineRenderCacheIdentity};
use mondrian_renderer::{
    basic_title_raster_request_identity,
    color::{RenderColorStageDiagnostics, WorkingColorModule},
    execute_prepared_visual_closure, prepare_bound_clip_effect_input_closure,
    prepare_bound_visual_frame_closure_for_targets, project_affine_to_sampled_extents,
    project_basic_title_transform, BasicTitleRasterFrame, BasicTitleRasterRequestIdentity,
    CpuColorFrame, PreparedAuxiliaryVisualSource, PreparedClipEffectInputSample,
    PreparedHeterogeneousEffectRoute, PreparedTimelinePreviewEffectRoutes,
    PreparedVisualAuthorSnapshotIdentity, PreparedVisualAuxiliaryAddress,
    PreparedVisualAuxiliaryKey, PreparedVisualChildCanvasPolicy, PreparedVisualExecutionAdapter,
    PreparedVisualExecutionError, PreparedVisualExecutionNodeInputs, PreparedVisualFrameClosure,
    PreparedVisualFrameClosureRequest, PreparedVisualFrameEvaluation,
    PreparedVisualFrameInvocation, PreparedVisualFrameNode, PreparedVisualFrameNodeId,
    PreparedVisualFrameTarget, PreparedVisualMaterializationContract, PreparedVisualNestedSample,
    PreparedVisualProgramBinding, PreparedVisualProgramCache, RenderColorTransformDiagnostics,
    TimelineAdjustmentLayer, TimelineBasicTitlePlan, TimelineCompositeDiagnostics,
    TimelineCompositeScratch, TimelineCpuCompositePrecision, TimelineEvaluationRequest,
    TimelineFrameExecutionRequest, TimelineMediaPlan, TimelinePreviewEffectRouteError,
    TimelineRenderPlanElement, TimelineSolidColorLayer, TimelineTemporalDemandBatch,
    TimelineTemporalSource, TimelineTemporalSourceDemand, TimelineTransitionInputPlan,
};
#[cfg(test)]
use mondrian_renderer::{
    prepared_visual_execution_semantic_trace, PreparedVisualExecutionSemanticTrace,
};
use mondrian_timeline::sequence::{MediaInputColorContext, ProgramColorContext, Sequence};

use super::preview_auxiliary::{
    collect_auxiliary_bindings, PreviewAuxiliaryAssetPlan, PreviewAuxiliaryAssetRequest,
    PreviewAuxiliaryAssetResolver, ResolvedAuxiliaryVisualEvidence,
};
mod auxiliary_budget;
pub(crate) mod auxiliary_projection;
mod clean_plate;
use super::preview_cpu_execution::{PreviewCpuExecutionDurations, PreviewCpuExecutionError};
use super::preview_execution::{
    PreviewDecodeExecutionSummary, PreviewOutputKey, PreviewSemanticIdentity,
    PreviewSemanticIdentityBuilder,
};
use super::preview_media_frame::{project_preview_media_transform, MediaPreviewFrame};
use super::preview_quality::PreviewRasterRequirement;
use super::preview_unavailability::{PreviewOutputStage, PreviewUnavailability};
use super::preview_viewer_plan::{
    resolved_preview_decode_execution, resolved_preview_presentation_quality,
    viewer_preview_cache_key_for_resolved_plan, viewer_preview_plan_allows_cross_call_reuse,
    ResolvedPreviewElement, ResolvedPreviewTransitionInput,
};
pub(crate) use clean_plate::CleanPlateSourceEvidence;

mod ordered;
pub(super) use ordered::{OrderedPlayback, OrderedPreviewSources};

/// Complete media-layer request emitted while materializing a prepared node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PreviewTimelineMediaRequest {
    pub(crate) stabilization_sources: Vec<mondrian_effects::stabilization::StabilizationSource>,
    /// Frozen requirement of the original reachable Clip graph.
    pub(crate) image_scale_requirement: mondrian_effects::EffectImageScaleRequirement,
    pub(crate) asset_id: AssetId,
    pub(crate) color_space_override: Option<ColorSpace>,
    pub(crate) alpha_interpretation: AlphaInterpretation,
    pub(crate) picture_overrides: mondrian_core::PictureInterpretationOverrides,
    /// Exact source-local decode target. The media Adapter alone lowers this
    /// value into an FFmpeg stream PTS.
    pub(crate) source_sample: mondrian_core::SourceSampleTarget,
    pub(crate) target_resolution: Resolution,
    pub(crate) input_color: MediaInputColorContext,
    /// Temporal execution, renderer-owned CPU prefixes and the existing nested
    /// CPU compositor require a working-memory result. Root full-GPU graphs
    /// retain the native/source-domain path.
    pub(crate) cpu_working_required: bool,
}

impl PreviewTimelineMediaRequest {
    pub(crate) fn requires_cpu_working_frame(&self) -> bool {
        self.cpu_working_required
            || self.image_scale_requirement == mondrian_effects::EffectImageScaleRequirement::Unit
    }
}

/// Exhaustive Adapter response for one media layer needed by Timeline execution.
#[derive(Clone)]
pub(crate) enum PreviewTimelineMediaFrame {
    Ready(MediaPreviewFrame),
    Pending { wait: PreviewTimelineMediaWait },
    Unavailable { reason: PreviewUnavailability },
}

/// Why an exact media request is pending.
///
/// A producer wait may be memoized until that producer publishes a result.
/// An admission retry has no producer yet and must be re-evaluated on the
/// next candidate pass; retaining it would suppress the retry that can make
/// forward progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewTimelineMediaWait {
    Producer,
    RetryAdmission,
}

/// Complete generated-title request emitted while materializing a prepared node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreviewTimelineTitleRequest {
    pub(crate) title: mondrian_core::EvaluatedBasicTitle,
    pub(crate) author_resolution: Resolution,
    pub(crate) sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    pub(crate) title_safe_margin: f32,
    pub(crate) target_resolution: Resolution,
    pub(crate) working_color_space: mondrian_core::WorkingColorSpace,
}

impl PreviewTimelineTitleRequest {
    pub(crate) fn identity(&self) -> BasicTitleRasterRequestIdentity {
        basic_title_raster_request_identity(
            &self.title,
            self.author_resolution,
            self.title_safe_margin,
            self.target_resolution,
            self.working_color_space,
            self.sample_aspect_ratio,
        )
    }
}

/// Exhaustive Adapter response for one generated title source.
#[derive(Clone)]
pub(crate) enum PreviewTimelineTitleFrame {
    Ready(BasicTitleRasterFrame),
    Pending,
    Unavailable { reason: PreviewUnavailability },
}

/// Typed dependency that keeps media identity distinct from generated work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewTimelinePendingDependency {
    Media {
        asset_id: AssetId,
        wait: PreviewTimelineMediaWait,
    },
    BasicTitle(BasicTitleRasterRequestIdentity),
    Execution {
        key: super::preview_visual_execution_task::VisualExecutionTaskKey,
    },
    Temporal {
        clip_id: mondrian_core::ClipId,
        /// Unresolved planned temporal source requests across the frozen closure.
        pending_sources: usize,
    },
}

/// Where the current Viewer demand needs an interactive Effect approximation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewEffectApproximation {
    #[default]
    None,
    Nested,
    Root,
}

impl PreviewEffectApproximation {
    pub(crate) const fn is_interactive(self) -> bool {
        !matches!(self, Self::None)
    }

    pub(crate) const fn needs_root_cpu(self) -> bool {
        matches!(self, Self::Root)
    }
}

/// Resolved root Viewer plan with an always-present semantic output identity
/// and separate cross-call reuse evidence.
pub(crate) struct ResolvedPreviewPlan {
    /// Original immutable recipes for late root CPU inputs; contains no pixels
    /// or execution bank and must not be reconstructed from current images.
    pub(crate) processor_sources:
        Option<super::preview_processor_sources::PreviewProcessorSourceWork>,
    pub(crate) working: Option<super::preview_frame_store::PreviewOwnedWorkingFrame>,
    /// Whole-closure CPU cost, admitted only if the root actually executes on CPU.
    pub(crate) cpu_materialization_active_bytes: u64,
    pub(crate) elements: Vec<ResolvedPreviewElement>,
    pub(crate) cache_key: PreviewOutputKey,
    pub(crate) cache_reusable: bool,
    pub(crate) approximation: PreviewEffectApproximation,
    pub(crate) color_context: ProgramColorContext,
    pub(crate) render_cache_identity: Option<TimelineRenderCacheIdentity>,
    pub(crate) sampling: mondrian_core::ImageSampling,
}

/// Ordered execution fact emitted while materializing nested Sequences.
pub(crate) enum PreviewTimelineExecutionFact {
    Composite(TimelineCompositeDiagnostics),
    ColorTransform(RenderColorTransformDiagnostics),
    ColorStage(RenderColorStageDiagnostics),
    CpuExecution(PreviewCpuExecutionDurations),
}

/// Ready plan plus all facts produced before final root presentation.
pub(crate) struct ResolvedPreviewTimeline {
    pub(crate) plan: ResolvedPreviewPlan,
    pub(crate) facts: Vec<PreviewTimelineExecutionFact>,
    #[cfg(test)]
    pub(crate) semantic_trace: PreparedVisualExecutionSemanticTrace,
}

/// Exhaustive root result without Window-owned pending inference.
#[expect(
    clippy::large_enum_variant,
    reason = "One resolution transfers existing frame and preparation owners inline; do not add a per-frame variant allocation"
)]
pub(crate) enum PreviewTimelineResolution {
    Ready(ResolvedPreviewTimeline),
    Empty,
    Pending {
        dependency: PreviewTimelinePendingDependency,
        /// Original attempt when the visual closure could already be frozen.
        preparation: Option<Box<PreviewTimelinePreparation>>,
    },
    Unavailable {
        reason: PreviewUnavailability,
    },
}

impl std::fmt::Debug for PreviewTimelineResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(_) => f.write_str("Ready"),
            Self::Empty => f.write_str("Empty"),
            Self::Pending { dependency, .. } => f.debug_tuple("Pending").field(dependency).finish(),
            Self::Unavailable { reason } => {
                f.debug_tuple("Unavailable").field(&reason.detail()).finish()
            }
        }
    }
}

/// Complete immutable frame contract for one Preview Timeline evaluation.
#[derive(Clone)]
pub(crate) struct PreviewTimelineFrameRequest<'a> {
    root_sequence: &'a Sequence,
    sequences: &'a [Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    allow_interactive_approximation: bool,
    allow_ordered: bool,
    color_context: ProgramColorContext,
    title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
}

impl<'a> PreviewTimelineFrameRequest<'a> {
    /// Bind one root frame to its exact author closure, raster, scale, and color context.
    pub(crate) fn new(
        root_sequence: &'a Sequence,
        sequences: &'a [Sequence],
        frame: i64,
        target_resolution: Resolution,
        runtime_scale: PreviewResolutionScale,
        color_context: ProgramColorContext,
    ) -> Self {
        Self {
            root_sequence,
            sequences,
            frame,
            target_resolution,
            runtime_scale,
            raster_requirement: PreviewRasterRequirement::Viewer,
            allow_interactive_approximation: false,
            allow_ordered: false,
            color_context,
            title_assets: None,
        }
    }

    pub(crate) fn with_raster_requirement(mut self, requirement: PreviewRasterRequirement) -> Self {
        self.raster_requirement = requirement;
        self
    }

    pub(crate) fn with_interactive_approximation(mut self, allow: bool) -> Self {
        self.allow_interactive_approximation = allow;
        self
    }

    pub(crate) fn with_ordered(mut self, allow: bool) -> Self {
        self.allow_ordered = allow;
        self
    }

    pub(crate) fn with_title_assets(
        mut self,
        assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
    ) -> Self {
        self.title_assets = assets;
        self
    }
}

/// Narrow source-materialization Adapters used by prepared Timeline execution.
pub(crate) struct PreviewTimelineSourceAdapters<'a, MediaFrame, TitleFrame> {
    media_frame: &'a mut MediaFrame,
    title_frame: &'a mut TitleFrame,
    auxiliary_asset: Option<&'a mut PreviewAuxiliaryAssetResolver<'a>>,
    grain_binding: Option<&'a mut PreviewGrainGraphBinder<'a>>,
    execute: Option<&'a mut dyn FnMut(Arc<PreparedPreviewTimelineWork>) -> PreviewTimelineWorkPoll>,
    freeze_media: Option<&'a mut clean_plate::FreezeMedia<'a>>,
}

impl<'a, MediaFrame, TitleFrame> PreviewTimelineSourceAdapters<'a, MediaFrame, TitleFrame> {
    /// Bind media and generated-title resolution for one evaluation call.
    pub(crate) fn new(media_frame: &'a mut MediaFrame, title_frame: &'a mut TitleFrame) -> Self {
        Self {
            media_frame,
            title_frame,
            auxiliary_asset: None,
            grain_binding: None,
            execute: None,
            freeze_media: None,
        }
    }
}

impl<'a, MediaFrame, TitleFrame> PreviewTimelineSourceAdapters<'a, MediaFrame, TitleFrame> {
    /// Resolve auxiliary Asset facts without opening a separate decoder.
    pub(crate) fn with_auxiliary_assets(
        mut self,
        resolver: &'a mut PreviewAuxiliaryAssetResolver<'a>,
    ) -> Self {
        self.auxiliary_asset = Some(resolver);
        self
    }

    pub(crate) fn with_execution(
        mut self,
        execute: &'a mut dyn FnMut(Arc<PreparedPreviewTimelineWork>) -> PreviewTimelineWorkPoll,
    ) -> Self {
        self.execute = Some(execute);
        self
    }

    pub(crate) fn with_frozen_media(
        mut self,
        freeze: &'a mut clean_plate::FreezeMedia<'a>,
    ) -> Self {
        self.freeze_media = Some(freeze);
        self
    }

    pub(crate) fn with_grain_binding(
        mut self,
        binder: &'a mut PreviewGrainGraphBinder<'a>,
    ) -> Self {
        self.grain_binding = Some(binder);
        self
    }
}

pub(crate) struct PreviewGrainGraphBinding<'a> {
    pub(crate) program: &'a mondrian_renderer::PreparedVisualProgram,
    pub(crate) media: &'a TimelineMediaPlan,
    pub(crate) clip_time: mondrian_core::TimelineTime,
    pub(crate) color_context: &'a ProgramColorContext,
    pub(crate) color_session: &'a mut mondrian_renderer::RenderCpuColorExecutionSession,
}

pub(crate) type PreviewGrainGraphBinder<'a> = dyn FnMut(
        PreviewGrainGraphBinding<'_>,
        Arc<CompiledEffectGraph>,
    ) -> Result<Arc<CompiledEffectGraph>, PreviewTimelineAbort>
    + 'a;

/// Generation-scoped execution authorities for production Preview evaluation.
pub(crate) struct PreviewTimelineExecutionBinding<'a> {
    programs: &'a RefCell<PreparedVisualProgramCache>,
    scratch: &'a RefCell<TimelineCompositeScratch>,
    generation: u64,
    cancellation: ExecutionCancellationToken,
    author_snapshot: PreparedVisualAuthorSnapshotIdentity,
    dependency_observer:
        &'a crate::app::preview_visual_dependencies::PreviewVisualDependencyObserver,
    heterogeneous_graph_budget: EffectGraphExecutionBudget,
}

impl<'a> PreviewTimelineExecutionBinding<'a> {
    /// Bind Program-cache trust, continuity generation, cancellation, and dependency observation.
    pub(crate) fn new(
        programs: &'a RefCell<PreparedVisualProgramCache>,
        scratch: &'a RefCell<TimelineCompositeScratch>,
        generation: u64,
        cancellation: ExecutionCancellationToken,
        author_snapshot: PreparedVisualAuthorSnapshotIdentity,
        dependency_observer: &'a crate::app::preview_visual_dependencies::PreviewVisualDependencyObserver,
        heterogeneous_graph_budget: EffectGraphExecutionBudget,
    ) -> Self {
        Self {
            programs,
            scratch,
            generation,
            cancellation,
            author_snapshot,
            dependency_observer,
            heterogeneous_graph_budget,
        }
    }
}

/// Collect the media dependencies of one frame without executing or scheduling them.
///
/// Prefetch and preroll iterate the same renderer-owned closure as real
/// execution, so neither Adapter can reinterpret nesting, quality, or color.
pub(crate) fn collect_preview_timeline_picture_demands(
    sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    color_context: ProgramColorContext,
) -> Result<Vec<PreviewTimelinePictureDemand>, PreviewUnavailability> {
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    collect_preview_timeline_picture_demands_with_programs(
        sequence,
        sequences,
        frame,
        target_resolution,
        runtime_scale,
        PreviewRasterRequirement::Viewer,
        color_context,
        &programs,
        &scratch,
        None,
        standalone_preview_heterogeneous_graph_budget(),
        None,
        None,
    )
}

/// Picture intent is retained until an Adapter with Asset facts can lower it.
/// A transparent auxiliary boundary still needs that validation, even though
/// it produces no decoder request.
pub(crate) enum PreviewTimelinePictureDemand {
    Media(PreviewTimelineMediaRequest),
    Auxiliary(PreviewAuxiliaryAssetRequest),
}

pub(crate) fn resolve_preview_picture_media_demands(
    demands: Vec<PreviewTimelinePictureDemand>,
    resolver: &mut PreviewAuxiliaryAssetResolver<'_>,
) -> Result<Vec<PreviewTimelineMediaRequest>, PreviewUnavailability> {
    let mut media = Vec::new();
    let mut seen_media = HashSet::new();
    let mut seen_auxiliary = HashSet::new();
    for demand in demands {
        let request = match demand {
            PreviewTimelinePictureDemand::Media(request) => Some(request),
            PreviewTimelinePictureDemand::Auxiliary(request) => {
                if !seen_auxiliary.insert(request.clone()) {
                    continue;
                }
                resolver(&request)?.media_request
            }
        };
        if let Some(request) = request {
            if seen_media.insert(request.clone()) {
                media.push(request);
            }
        }
    }
    Ok(media)
}

/// Legacy media-only test Adapter must fail rather than omit an unbound source.
#[cfg(test)]
pub(crate) fn collect_preview_timeline_media_demands(
    sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    color_context: ProgramColorContext,
) -> Result<Vec<PreviewTimelineMediaRequest>, PreviewUnavailability> {
    resolve_preview_picture_media_demands(
        collect_preview_timeline_picture_demands(
            sequence,
            sequences,
            frame,
            target_resolution,
            runtime_scale,
            color_context,
        )?,
        &mut |_| {
            Err(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "media-only collector requires an auxiliary Asset resolver",
            )
            .into())
        },
    )
}

fn prepare_preview_timeline_sources(
    graph: PreviewTimelineGraph<'_>,
    request: &PreviewTimelineFrameRequest<'_>,
    clip_input: Option<&PreparedClipEffectInputSample>,
    grain_binding: &mut Option<&mut PreviewGrainGraphBinder<'_>>,
) -> Result<PreviewTimelinePreparation, PreviewTimelineAbort> {
    let (closure, _ordered) = prepare_preview_frame_closure_with_admission(
        graph,
        request.root_sequence,
        request.sequences,
        request.frame.max(0),
        request.target_resolution,
        request.color_context.clone(),
        request.runtime_scale,
        request.raster_requirement,
        false,
        false,
        clip_input,
        grain_binding,
    )?;
    let demands = collect_prepared_visual_source_demands(&closure)
        .map_err(PreviewTimelineAbort::Unavailable)?;
    let frozen_programs = closure
        .nodes()
        .iter()
        .map(|node| (node.sequence_id(), Arc::clone(node.program())))
        .collect();
    let closure = Arc::new(closure);
    Ok(PreviewTimelinePreparation {
        source_definitions: None,
        original_closure: Arc::clone(&closure),
        closure,
        frozen_programs,
        unavailable_visual: Default::default(),
        unavailable_auxiliary: Vec::new(),
        projection_context: None,
        demands,
        state: PreviewPreparationState::Sources(PreviewSourcePreparation::default()),
        author_snapshot: graph.author_snapshot,
        graph_budget: graph.heterogeneous_graph_budget,
        runtime_scale: request.runtime_scale,
        raster_requirement: request.raster_requirement,
        allow_interactive_approximation: false,
        allow_ordered: false,
        ordered: None,
    })
}

pub(crate) fn collect_preview_timeline_picture_demands_with_programs(
    sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    color_context: ProgramColorContext,
    programs: &RefCell<PreparedVisualProgramCache>,
    scratch: &RefCell<TimelineCompositeScratch>,
    author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
    heterogeneous_graph_budget: EffectGraphExecutionBudget,
    mut auxiliary_asset: Option<&mut PreviewAuxiliaryAssetResolver<'_>>,
    mut grain_binding: Option<&mut PreviewGrainGraphBinder<'_>>,
) -> Result<Vec<PreviewTimelinePictureDemand>, PreviewUnavailability> {
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs,
        scratch,
        dependency_observer: None,
        generation: 0,
        cancellation: &cancellation,
        author_snapshot,
        heterogeneous_graph_budget,
    };
    let request = PreviewTimelineFrameRequest::new(
        sequence,
        sequences,
        frame,
        target_resolution,
        runtime_scale,
        color_context,
    )
    .with_raster_requirement(raster_requirement);
    let mut prepared = prepare_preview_timeline_sources(graph, &request, None, &mut grain_binding)
        .map_err(|abort| match abort {
            PreviewTimelineAbort::Unavailable(reason) => reason,
            PreviewTimelineAbort::Pending { .. } => PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "prefetch planning cannot acquire fixed-source calibration pixels",
            ),
        })?;
    let resolve_sources = auxiliary_asset.is_some()
        && prepared
            .demands
            .iter()
            .any(|demand| matches!(demand, PreparedPreviewSourceDemand::Auxiliary(_)));
    let demands = if resolve_sources {
        auxiliary_projection::prepare_sources(
            &mut prepared,
            graph,
            &request,
            &mut auxiliary_asset,
            &mut grain_binding,
        )
        .map_err(|abort| match abort {
            PreviewTimelineAbort::Unavailable(reason) => reason,
            PreviewTimelineAbort::Pending { .. } => PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "auxiliary source changed during prefetch planning",
            ),
        })?
    } else {
        std::mem::take(&mut prepared.demands)
    };
    let PreviewPreparationState::Sources(sources) = &prepared.state else {
        unreachable!("prefetch resolves source metadata only");
    };
    let mut picture = Vec::new();
    for demand in demands {
        match demand {
            PreparedPreviewSourceDemand::Media { request, .. } => {
                picture.push(PreviewTimelinePictureDemand::Media(request))
            }
            PreparedPreviewSourceDemand::Auxiliary(request) if resolve_sources => {
                let plan = sources.auxiliary.get(&request).ok_or_else(|| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::MediaResolution,
                        "active auxiliary source has no prefetched plan",
                    )
                })?;
                if let Some(media) = &plan.media_request {
                    picture.push(PreviewTimelinePictureDemand::Media(media.clone()));
                }
            }
            PreparedPreviewSourceDemand::Auxiliary(request) => {
                picture.push(PreviewTimelinePictureDemand::Auxiliary(request))
            }
            PreparedPreviewSourceDemand::BasicTitle(_) => {}
        }
    }
    Ok(picture)
}

/// Materialize one prepared root closure for both Window and Headless.
#[cfg(any(test, feature = "validation"))]
pub(crate) fn resolve_preview_timeline(
    sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    color_context: ProgramColorContext,
    media_frame: &mut impl FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    title_frame: &mut impl FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
) -> PreviewTimelineResolution {
    let programs = RefCell::new(PreparedVisualProgramCache::default());
    let scratch = RefCell::new(TimelineCompositeScratch::default());
    resolve_preview_timeline_with_programs(
        sequence,
        sequences,
        frame,
        target_resolution,
        runtime_scale,
        color_context,
        media_frame,
        title_frame,
        &programs,
        &scratch,
    )
}

#[cfg(any(test, feature = "validation"))]
pub(crate) fn resolve_preview_timeline_with_programs(
    sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    target_resolution: Resolution,
    runtime_scale: PreviewResolutionScale,
    color_context: ProgramColorContext,
    media_frame: &mut impl FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    title_frame: &mut impl FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
    programs: &RefCell<PreparedVisualProgramCache>,
    scratch: &RefCell<TimelineCompositeScratch>,
) -> PreviewTimelineResolution {
    let cancellation = ExecutionCancellationToken::new();
    let graph = PreviewTimelineGraph {
        programs,
        scratch,
        dependency_observer: None,
        generation: 0,
        cancellation: &cancellation,
        author_snapshot: None,
        heterogeneous_graph_budget: standalone_preview_heterogeneous_graph_budget(),
    };
    resolve_preview_timeline_with_graph(
        PreviewTimelineFrameRequest::new(
            sequence,
            sequences,
            frame,
            target_resolution,
            runtime_scale,
            color_context,
        ),
        PreviewTimelineSourceAdapters::new(media_frame, title_frame),
        graph,
        None,
    )
}

pub(crate) fn resolve_preview_timeline_with_programs_and_observer<MediaFrame, TitleFrame>(
    request: PreviewTimelineFrameRequest<'_>,
    adapters: PreviewTimelineSourceAdapters<'_, MediaFrame, TitleFrame>,
    binding: PreviewTimelineExecutionBinding<'_>,
    preparation: Option<Box<PreviewTimelinePreparation>>,
) -> PreviewTimelineResolution
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    let cancellation = binding.cancellation;
    let graph = PreviewTimelineGraph {
        programs: binding.programs,
        scratch: binding.scratch,
        dependency_observer: Some(binding.dependency_observer),
        generation: binding.generation,
        cancellation: &cancellation,
        author_snapshot: Some(binding.author_snapshot),
        heterogeneous_graph_budget: binding.heterogeneous_graph_budget,
    };
    resolve_preview_timeline_with_graph(request, adapters, graph, preparation)
}

fn resolve_preview_timeline_with_graph<MediaFrame, TitleFrame>(
    request: PreviewTimelineFrameRequest<'_>,
    adapters: PreviewTimelineSourceAdapters<'_, MediaFrame, TitleFrame>,
    graph: PreviewTimelineGraph<'_>,
    preparation: Option<Box<PreviewTimelinePreparation>>,
) -> PreviewTimelineResolution
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    if graph.cancellation.is_canceled()
        || preparation.as_ref().is_some_and(|prepared| {
            prepared.request().generation() == graph.generation
                && (prepared.request().cancellation().is_canceled()
                    || prepared.request().cancellation().deadline()
                        != graph.cancellation.deadline())
        })
    {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineEvaluation,
                "Preview preparation lost its original cancellation or deadline scope",
            ),
        };
    }
    let preparation = preparation.filter(|prepared| prepared.matches(&request, graph));
    let sequence = request.root_sequence;
    let sequences = request.sequences;
    let frame = request.frame;
    let target_resolution = request.target_resolution;
    let runtime_scale = request.runtime_scale;
    let raster_requirement = request.raster_requirement;
    let allow_interactive_approximation = request.allow_interactive_approximation;
    let allow_ordered = request.allow_ordered;
    let color_context = request.color_context.clone();
    let PreviewTimelineSourceAdapters {
        media_frame,
        title_frame,
        mut auxiliary_asset,
        mut grain_binding,
        execute,
        mut freeze_media,
    } = adapters;
    let scratch = graph.scratch;
    let mut preparation = match preparation {
        Some(prepared) => prepared,
        None => {
            let mut ordered = None;
            let closure = match prepare_preview_frame_closure_with_admission(
                graph,
                sequence,
                sequences,
                frame.max(0),
                target_resolution,
                color_context.clone(),
                runtime_scale,
                raster_requirement,
                allow_interactive_approximation,
                allow_ordered,
                None,
                &mut grain_binding,
            ) {
                Ok((closure, needs_ordered)) => {
                    if needs_ordered {
                        let planned = sequence
                            .last_content_frame()
                            .map_err(|error| {
                                PreviewUnavailability::blocked(
                                    PreviewOutputStage::TimelineEvaluation,
                                    error.to_string(),
                                )
                            })
                            .and_then(|last| {
                                ordered::OrderedPreview::capture(
                                    graph,
                                    sequence,
                                    sequences,
                                    preview_child_canvas_policy(runtime_scale, raster_requirement)?,
                                    frame.max(last),
                                )
                            });
                        match planned {
                            Ok(planned) => ordered = Some(planned),
                            Err(reason) => {
                                return PreviewTimelineResolution::Unavailable { reason }
                            }
                        }
                    }
                    closure
                }
                Err(PreviewTimelineAbort::Pending { dependency }) => {
                    return PreviewTimelineResolution::Pending { dependency, preparation: None }
                }
                Err(PreviewTimelineAbort::Unavailable(reason)) => {
                    return PreviewTimelineResolution::Unavailable { reason }
                }
            };
            let demands = if ordered.is_some() {
                Vec::new()
            } else {
                match collect_prepared_visual_source_demands(&closure) {
                    Ok(demands) => demands,
                    Err(reason) => return PreviewTimelineResolution::Unavailable { reason },
                }
            };
            let source_sequence_index = std::cell::OnceCell::new();
            let source_definitions = if ordered.is_some() {
                None
            } else {
                match super::preview_processor_sources::PreviewProcessorSourceDefinitions::capture(
                    &closure,
                    preview_child_canvas_policy(runtime_scale, raster_requirement)
                        .expect("validated child policy"),
                    |id| {
                        let index = source_sequence_index.get_or_init(|| {
                            sequences
                                .iter()
                                .map(|sequence| (sequence.id, sequence))
                                .collect::<HashMap<_, _>>()
                        });
                        let child = index.get(&id).copied().ok_or_else(|| {
                            PreviewUnavailability::failed(
                                PreviewOutputStage::TimelineEvaluation,
                                "declared child is outside the original author snapshot",
                            )
                        })?;
                        graph.resolve_program(child).map(|binding| binding.program().clone())
                    },
                ) {
                    Ok(definitions) => definitions,
                    Err(reason) => return PreviewTimelineResolution::Unavailable { reason },
                }
            };
            let closure = Arc::new(closure);
            let frozen_programs = closure
                .nodes()
                .iter()
                .map(|node| (node.sequence_id(), Arc::clone(node.program())))
                .collect();
            Box::new(PreviewTimelinePreparation {
                source_definitions,
                original_closure: Arc::clone(&closure),
                closure,
                frozen_programs,
                unavailable_visual: Default::default(),
                unavailable_auxiliary: Vec::new(),
                projection_context: None,
                demands,
                state: PreviewPreparationState::Sources(PreviewSourcePreparation::default()),
                author_snapshot: graph.author_snapshot,
                graph_budget: graph.heterogeneous_graph_budget,
                runtime_scale,
                raster_requirement,
                allow_interactive_approximation,
                allow_ordered,
                ordered,
            })
        }
    };
    if let PreviewPreparationState::Executing(owner) = &preparation.state {
        let work = Arc::clone(&owner.work);
        return poll_prepared_preview_work(preparation, work, scratch, execute);
    }
    let active_demands = match auxiliary_projection::prepare_sources(
        &mut preparation,
        graph,
        &request,
        &mut auxiliary_asset,
        &mut grain_binding,
    ) {
        Ok(demands) => demands,
        Err(PreviewTimelineAbort::Pending { dependency }) => {
            return PreviewTimelineResolution::Pending {
                dependency,
                preparation: Some(preparation),
            };
        }
        Err(PreviewTimelineAbort::Unavailable(reason)) => {
            return PreviewTimelineResolution::Unavailable { reason };
        }
    };
    let closure = &preparation.closure;
    let sampling = match closure
        .node(closure.root())
        .and_then(|node| node.materialization_contract().image_sampling(target_resolution).ok())
    {
        Some(sampling) => sampling,
        None => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "frozen Preview owner has invalid output sampling",
                ),
            }
        }
    };
    let mut materialization_bytes = match closure.conservative_cpu_materialization_active_bytes() {
        Ok(bytes) => bytes,
        Err(error) => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    format!("Preview visual-closure resource estimate failed closed: {error}"),
                ),
            };
        }
    };
    let mut nested_materialization_bytes =
        match closure.conservative_cpu_nested_materialization_active_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                return PreviewTimelineResolution::Unavailable {
                    reason: PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    ),
                }
            }
        };
    if let Err(error) = scratch.borrow().admit_cpu_active_working_set(
        nested_materialization_bytes,
        TimelineCpuCompositePrecision::Float32,
    ) {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!("Preview nested visual closure exceeds its CPU working-set grant: {error}"),
            ),
        };
    }
    // Source admission and readiness precede all DSP, including child nodes.
    // Otherwise a later Pending can replay an already-executed child on retry.
    let admission = admit_prepared_preview_source_pixels(
        match &mut preparation.state {
            PreviewPreparationState::Sources(sources) => sources,
            PreviewPreparationState::Executing(_) => unreachable!("handled dispatched work"),
        },
        &active_demands,
        media_frame,
        title_frame,
    );
    if graph.cancellation.is_canceled() || preparation.request().cancellation().is_canceled() {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineEvaluation,
                "Preview preparation was canceled",
            ),
        };
    }
    let pending = match admission {
        Ok(()) => None,
        Err(PreviewTimelineAbort::Pending { dependency }) => Some(dependency),
        Err(PreviewTimelineAbort::Unavailable(reason)) => {
            return PreviewTimelineResolution::Unavailable { reason }
        }
    };
    if pending.is_none() && preparation.ordered.is_none() {
        let sources = match &preparation.state {
            PreviewPreparationState::Sources(sources) => sources,
            PreviewPreparationState::Executing(_) => unreachable!("handled dispatched work"),
        };
        if let Err(reason) =
            bind_ready_preview_domains(Arc::make_mut(&mut preparation.closure), sources)
        {
            return PreviewTimelineResolution::Unavailable { reason };
        }
        let bound = &preparation.closure;
        materialization_bytes = match bound.conservative_cpu_materialization_active_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                return PreviewTimelineResolution::Unavailable {
                    reason: PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    ),
                }
            }
        };
        nested_materialization_bytes =
            match bound.conservative_cpu_nested_materialization_active_bytes() {
                Ok(bytes) => bytes,
                Err(error) => {
                    return PreviewTimelineResolution::Unavailable {
                        reason: PreviewUnavailability::blocked(
                            PreviewOutputStage::TimelineEvaluation,
                            error.to_string(),
                        ),
                    }
                }
            };
    }
    let Some(title_bytes) = preparation.retained_title_bytes() else {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::blocked(
                PreviewOutputStage::GeneratedSource,
                "retained title input size overflowed",
            ),
        };
    };
    let Some(active_bytes) = nested_materialization_bytes.checked_add(title_bytes) else {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::blocked(
                PreviewOutputStage::GeneratedSource,
                "Preview active input size overflowed",
            ),
        };
    };
    if let Err(error) = scratch
        .borrow()
        .admit_cpu_active_working_set(active_bytes, TimelineCpuCompositePrecision::Float32)
    {
        return PreviewTimelineResolution::Unavailable {
            reason: PreviewUnavailability::blocked(
                PreviewOutputStage::GeneratedSource,
                error.to_string(),
            ),
        };
    }
    materialization_bytes = match materialization_bytes.checked_add(title_bytes) {
        Some(bytes) => bytes,
        None => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::blocked(
                    PreviewOutputStage::GeneratedSource,
                    "Preview materialization size overflowed",
                ),
            }
        }
    };
    if let Some(dependency) = pending {
        return PreviewTimelineResolution::Pending { dependency, preparation: Some(preparation) };
    }
    let plates = match clean_plate::prepare(
        &preparation.closure,
        graph,
        &request,
        &mut freeze_media,
        media_frame,
        title_frame,
        &mut auxiliary_asset,
        &mut grain_binding,
    ) {
        Ok(plates) => plates,
        Err(PreviewTimelineAbort::Pending { dependency }) => {
            return PreviewTimelineResolution::Pending {
                dependency,
                preparation: Some(preparation),
            };
        }
        Err(PreviewTimelineAbort::Unavailable(reason)) => {
            return PreviewTimelineResolution::Unavailable { reason };
        }
    };
    #[cfg(test)]
    let semantic_trace = match prepared_visual_execution_semantic_trace(&preparation.closure) {
        Ok(trace) => trace,
        Err(error) => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    format!("Preview visual validation trace failed closed: {error}"),
                ),
            }
        }
    };
    let sources = match &mut preparation.state {
        PreviewPreparationState::Sources(sources) => std::mem::take(sources),
        PreviewPreparationState::Executing(_) => unreachable!("handled dispatched work"),
    };
    let auxiliary_estimate = match auxiliary_budget::estimate_prepared_auxiliary_working_set(
        &preparation.closure,
        &sources,
    ) {
        Ok(bytes) => bytes,
        Err(reason) => return PreviewTimelineResolution::Unavailable { reason },
    };
    let auxiliary_preparation_bytes = auxiliary_estimate.working_bytes;
    let auxiliary_total_bytes = match auxiliary_preparation_bytes
        .checked_add(preparation.projection_context.as_ref().map_or(0, |context| context.bytes))
    {
        Some(bytes) => bytes,
        None => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::blocked(
                    PreviewOutputStage::InputAdaptation,
                    "auxiliary projection metadata size overflowed",
                ),
            }
        }
    };
    let auxiliary_bytes = match u64::try_from(auxiliary_total_bytes) {
        Ok(bytes) => bytes,
        Err(_) => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::blocked(
                    PreviewOutputStage::InputAdaptation,
                    "auxiliary working pixel size overflowed",
                ),
            }
        }
    };
    materialization_bytes = match materialization_bytes.checked_add(auxiliary_bytes) {
        Some(bytes) => bytes,
        None => {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::blocked(
                    PreviewOutputStage::InputAdaptation,
                    "Preview auxiliary materialization size overflowed",
                ),
            }
        }
    };
    if let Err(error) = nested_materialization_bytes
        .checked_add(auxiliary_bytes)
        .ok_or_else(|| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::InputAdaptation,
                "nested auxiliary working size overflowed",
            )
        })
        .and_then(|bytes| {
            scratch
                .borrow()
                .admit_cpu_active_working_set(bytes, TimelineCpuCompositePrecision::Float32)
                .map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::InputAdaptation,
                        error.to_string(),
                    )
                })
        })
    {
        return PreviewTimelineResolution::Unavailable { reason: error };
    }
    // Retaining every frozen leaf until Viewer recording is optional. Reserve
    // both the full closure overlap and a live Store lease before doing so.
    let temporal_gpu_input_bytes = auxiliary_estimate.retained_temporal_bytes.filter(|&bytes| {
        bytes != 0
            && u64::try_from(bytes)
                .ok()
                .and_then(|bytes| materialization_bytes.checked_add(bytes))
                .is_some_and(|total| {
                    scratch
                        .borrow()
                        .admit_cpu_active_working_set(total, TimelineCpuCompositePrecision::Float32)
                        .is_ok()
                })
    });
    let mut identity =
        PreviewSemanticIdentityBuilder::new(b"mondrian.preview.prepared-execution.v1");
    uuid::Uuid::new_v4().hash(&mut identity);
    let interest =
        Arc::new(PreviewTimelineWorkInterest { cancellation: std::sync::OnceLock::new() });
    let clean_plate_evidence = plates.evidence();
    let work = Arc::new(PreparedPreviewTimelineWork {
        source_definitions: preparation.source_definitions.clone(),
        key: super::preview_visual_execution_task::VisualExecutionTaskKey::from_complete_semantic_fingerprint(
            identity.finish_identity().semantic_fingerprint()),
        closure: Arc::clone(&preparation.closure),
        projection_context: preparation.projection_context.clone(),
        sources,
        plates,
        clean_plate_evidence,
        materialization_bytes,
        auxiliary_preparation_bytes,
        auxiliary_work_reservation: std::sync::OnceLock::new(),
        temporal_gpu_input_bytes,
        temporal_gpu_input_lease: std::sync::OnceLock::new(),
        sampling,
        cache_enabled: sequence.settings.preview.cache_enabled,
        processor_source_snapshot: std::sync::OnceLock::new(),
        interest: Arc::downgrade(&interest),
        ordered: preparation.ordered.take(),
        #[cfg(test)]
        semantic_trace,
    });
    preparation.state = PreviewPreparationState::Executing(PreviewTimelineWorkOwner {
        work: Arc::clone(&work),
        _interest: interest,
    });
    poll_prepared_preview_work(preparation, work, scratch, execute)
}

fn poll_prepared_preview_work(
    preparation: Box<PreviewTimelinePreparation>,
    work: Arc<PreparedPreviewTimelineWork>,
    scratch: &RefCell<TimelineCompositeScratch>,
    execute: Option<&mut dyn FnMut(Arc<PreparedPreviewTimelineWork>) -> PreviewTimelineWorkPoll>,
) -> PreviewTimelineResolution {
    match execute {
        Some(execute) => match execute(Arc::clone(&work)) {
            PreviewTimelineWorkPoll::Pending => PreviewTimelineResolution::Pending {
                dependency: PreviewTimelinePendingDependency::Execution { key: work.key },
                preparation: Some(preparation),
            },
            PreviewTimelineWorkPoll::Finished(output) => output,
        },
        None => work.execute_inline(scratch),
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "Forward the existing resolution and its leases directly through the single work poll"
)]
pub(crate) enum PreviewTimelineWorkPoll {
    Pending,
    Finished(PreviewTimelineResolution),
}

/// Immutable, source-ready work. Its owners survive producer/Broker waits;
/// execution never reopens author state or calls the initial source adapters.
pub(crate) struct PreparedPreviewTimelineWork {
    source_definitions:
        Option<Arc<super::preview_processor_sources::PreviewProcessorSourceDefinitions>>,
    key: super::preview_visual_execution_task::VisualExecutionTaskKey,
    closure: Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
    projection_context: Option<Arc<auxiliary_projection::PreviewAuxiliaryProjectionContext>>,
    sources: PreviewSourcePreparation,
    plates: clean_plate::Plan,
    clean_plate_evidence: Option<Arc<CleanPlateSourceEvidence>>,
    materialization_bytes: u64,
    auxiliary_preparation_bytes: usize,
    auxiliary_work_reservation:
        std::sync::OnceLock<super::preview_auxiliary::PreviewAuxiliaryWorkReservation>,
    temporal_gpu_input_bytes: Option<usize>,
    temporal_gpu_input_lease: std::sync::OnceLock<Arc<mondrian_playback::ViewerFrameWorkLease>>,
    sampling: mondrian_core::ImageSampling,
    cache_enabled: bool,
    processor_source_snapshot: std::sync::OnceLock<
        Result<super::preview_processor_sources::PreviewProcessorSourceWork, PreviewUnavailability>,
    >,
    interest: std::sync::Weak<PreviewTimelineWorkInterest>,
    ordered: Option<ordered::OrderedPreview>,
    #[cfg(test)]
    semantic_trace: PreparedVisualExecutionSemanticTrace,
}

impl std::fmt::Debug for PreparedPreviewTimelineWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedPreviewTimelineWork")
            .field("key", &self.key)
            .field("generation", &self.request().generation())
            .finish()
    }
}

type ProcessorMediaBinding = (
    Arc<mondrian_renderer::PreparedTimelineClipInputPlan>,
    super::preview_access_mode::MediaPreviewKey,
);

fn ready_preview_media_key(
    frame: &PreviewTimelineMediaFrame,
) -> Option<&super::preview_access_mode::MediaPreviewKey> {
    match frame {
        PreviewTimelineMediaFrame::Ready(frame) => frame.source_key(),
        _ => None,
    }
}

impl PreparedPreviewTimelineWork {
    pub(crate) fn clean_plate_evidence(&self) -> Option<&Arc<CleanPlateSourceEvidence>> {
        self.clean_plate_evidence.as_ref()
    }

    pub(crate) fn admit_temporal_gpu_inputs(
        &self,
        store: &mut super::preview_frame_store::PreviewFrameStoreAdapter,
    ) {
        if let Some(bytes) = self.temporal_gpu_input_bytes
            && self.temporal_gpu_input_lease.get().is_none()
            && let Some(lease) = store.reserve_working_result(bytes)
        {
            let _ = self.temporal_gpu_input_lease.set(Arc::new(lease));
        }
    }

    pub(crate) fn admit_auxiliary_working_set(
        &self,
        store: &mut super::preview_frame_store::PreviewFrameStoreAdapter,
    ) -> Result<(), PreviewUnavailability> {
        if let Some(context) = &self.projection_context {
            context.admit(store)?;
        }
        if self.auxiliary_work_reservation.get().is_some() || self.auxiliary_preparation_bytes == 0
        {
            return Ok(());
        }
        if let Some(reservation) = super::preview_auxiliary::reserve_auxiliary_working_set(
            store,
            self.auxiliary_preparation_bytes,
        )? {
            let _ = self.auxiliary_work_reservation.set(reservation);
        }
        Ok(())
    }

    pub(crate) fn validate_auxiliary_working_set(
        &self,
    ) -> Result<(), super::preview_cpu_execution::PreviewCpuExecutionError> {
        if let Some(context) = &self.projection_context {
            context.validate()?;
        }
        super::preview_auxiliary::validate_auxiliary_working_reservation(
            self.auxiliary_preparation_bytes,
            self.auxiliary_work_reservation.get(),
        )
    }

    fn collect_processor_source_bindings<'key>(
        closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
        mut lookup: impl FnMut(
            &PreviewTimelineMediaRequest,
        ) -> Option<&'key super::preview_access_mode::MediaPreviewKey>,
        bindings: &mut Vec<ProcessorMediaBinding>,
    ) -> Result<(), PreviewUnavailability> {
        let mut bind = |plan: Arc<mondrian_renderer::PreparedTimelineClipInputPlan>,
                        request: PreviewTimelineMediaRequest| {
            let key = lookup(&request).ok_or_else(|| {
                PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "prepared processor input lost its original media source key",
                )
            })?;
            bindings.push((plan, key.clone()));
            Ok::<_, PreviewUnavailability>(())
        };
        for node in closure.nodes() {
            let color = node.color_context();
            let resolution = node.execution_resolution();
            for batch in node.evaluation().temporal_batches() {
                if !batch.graph().requires_processor_input_service() {
                    continue;
                }
                let input_plan = Arc::new(
                    node.program()
                        .clip_processor_input_plan(
                            batch.placement(),
                            node.evaluation().execution_request(),
                        )
                        .map_err(|error| {
                            PreviewUnavailability::failed(
                                PreviewOutputStage::TimelineEvaluation,
                                error.to_string(),
                            )
                        })?,
                );
                for demand in batch.source_demands() {
                    if let TimelineTemporalSource::Media {
                        asset_id,
                        source_sample,
                        color_space_override,
                        alpha_interpretation,
                        picture_overrides,
                        auto_tone_map,
                    } = demand.source
                    {
                        bind(
                            Arc::clone(&input_plan),
                            preview_temporal_media_request(
                                asset_id,
                                source_sample,
                                color_space_override,
                                alpha_interpretation,
                                picture_overrides,
                                auto_tone_map,
                                resolution,
                                color,
                                batch.graph().image_scale_requirement(),
                            ),
                        )?;
                    }
                }
            }
            let routes = node.evaluation().payload();
            let mut media = |media: &TimelineMediaPlan| -> Result<(), PreviewUnavailability> {
                let plan = routes
                    .processor_input_plan_for(media.placement, &media.effect_graph)
                    .map_err(|error| {
                        PreviewUnavailability::failed(
                            PreviewOutputStage::TimelineEvaluation,
                            error.to_string(),
                        )
                    })?;
                if let Some(plan) = plan {
                    let request = preview_node_media_request(node, media).map_err(|error| {
                        PreviewUnavailability::failed(
                            PreviewOutputStage::TimelineEvaluation,
                            error.to_string(),
                        )
                    })?;
                    bind(Arc::clone(plan), request)?;
                }
                Ok(())
            };
            for element in &node.evaluation().plan().elements {
                match element {
                    TimelineRenderPlanElement::Media(input) => media(input)?,
                    TimelineRenderPlanElement::CrossDissolve(transition) => {
                        for input in [&transition.left, &transition.right] {
                            if let TimelineTransitionInputPlan::Media(input) = input {
                                media(input)?;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Keep the exact editor and Question authority out of an approximate task.
    pub(crate) fn materializes_interactive_approximation(&self) -> bool {
        self.closure.nodes().iter().any(|node| {
            node.id() != self.closure.root()
                && node.evaluation().payload().uses_interactive_approximation()
        })
    }

    /// Ordinary root planning is inline. This predicate only selects work
    /// that can execute an Effect or materialize a child during preparation.
    pub(crate) fn needs_visual_worker(&self) -> bool {
        self.ordered.is_some()
            || self.closure.nodes().len() > 1
            || self.closure.nodes().iter().any(|node| {
                !node.evaluation().temporal_batches().is_empty()
                    || node.evaluation().plan().elements.iter().any(|element| {
                        matches!(element, TimelineRenderPlanElement::RegisteredTransition(_))
                    })
            })
    }

    pub(crate) fn ordered_media_assets(&self) -> Option<&std::collections::BTreeSet<AssetId>> {
        self.ordered.as_ref().map(ordered::OrderedPreview::media_assets)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_ordered(
        &self,
        sources: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: &mut super::preview_processor_sources::PreviewProcessorSourceClient<'_>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        playback: Option<&mut Option<OrderedPlayback>>,
    ) -> PreviewTimelineResolution {
        self.ordered
            .as_ref()
            .expect("ordered Preview work")
            .execute(self, sources, scratch, control, client, blocked, playback)
    }

    /// An inline root still hands off its original source recipes when a later
    /// CPU route can fetch an original image producer after inline preparation.
    pub(crate) fn needs_processor_source_handoff(&self) -> bool {
        self.source_definitions.is_some()
    }

    pub(crate) fn execute_inline(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
    ) -> PreviewTimelineResolution {
        let mut checkpoint = || {
            self.request()
                .cancellation()
                .is_canceled()
                .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
        };
        let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
        let mut result = self.execute(scratch, &mut control, None, &mut None);
        if let PreviewTimelineResolution::Ready(resolved) = &mut result {
            resolved.plan.processor_sources = self
                .processor_source_snapshot
                .get()
                .and_then(|sources| sources.as_ref().ok())
                .cloned();
        }
        result
    }

    /// Capture immutable source facts once per prepared attempt. Repeated Broker
    /// submissions share them while retaining their actual scheduling policy.
    pub(crate) fn processor_sources(
        &self,
        policy: super::preview_access_mode::PreviewMediaWorkPolicy,
        freeze: impl FnMut(
            PreviewTimelineMediaRequest,
        )
            -> Result<super::preview_access_mode::MediaPreviewKey, PreviewUnavailability>,
    ) -> Result<super::preview_processor_sources::PreviewProcessorSourceWork, PreviewUnavailability>
    {
        self.processor_source_snapshot
            .get_or_init(|| {
                let mut sources = self.resolved_processor_sources(policy)?;
                sources.freeze_processor_sources(freeze)?;
                Ok(sources)
            })
            .as_ref()
            .map(|sources| sources.clone().with_policy(policy))
            .map_err(Clone::clone)
    }

    fn resolved_processor_sources(
        &self,
        policy: super::preview_access_mode::PreviewMediaWorkPolicy,
    ) -> Result<super::preview_processor_sources::PreviewProcessorSourceWork, PreviewUnavailability>
    {
        resolved_processor_sources(
            &self.closure,
            &self.sources,
            self.source_definitions.clone(),
            policy,
        )
    }

    pub(crate) fn key(&self) -> super::preview_visual_execution_task::VisualExecutionTaskKey {
        self.key
    }
}

fn resolved_processor_sources(
    closure: &Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
    sources: &PreviewSourcePreparation,
    definitions: Option<Arc<super::preview_processor_sources::PreviewProcessorSourceDefinitions>>,
    policy: super::preview_access_mode::PreviewMediaWorkPolicy,
) -> Result<super::preview_processor_sources::PreviewProcessorSourceWork, PreviewUnavailability> {
    let mut bindings = Vec::new();
    let mut bind = |node: PreparedVisualFrameNodeId,
                    plan: Arc<mondrian_renderer::PreparedTimelineClipInputPlan>,
                    request: PreviewTimelineMediaRequest,
                    required: bool| {
        let key = match sources.media.get(&request) {
            Some(PreviewTimelineMediaFrame::Ready(frame)) => frame.source_key(),
            _ => None,
        };
        if let Some(key) = key {
            bindings.push((node, plan, key.clone()));
        } else if required {
            return Err(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                "prepared processor input lost its original media source key",
            ));
        }
        Ok::<_, PreviewUnavailability>(())
    };
    for node in closure.nodes() {
        let color = node.color_context();
        let resolution = node.execution_resolution();
        for batch in node.evaluation().temporal_batches() {
            let input_plan = Arc::new(
                node.program()
                    .clip_processor_input_plan(
                        batch.placement(),
                        node.evaluation().execution_request(),
                    )
                    .map_err(|error| {
                        PreviewUnavailability::failed(
                            PreviewOutputStage::TimelineEvaluation,
                            error.to_string(),
                        )
                    })?,
            );
            for demand in batch.source_demands() {
                if let TimelineTemporalSource::Media {
                    asset_id,
                    source_sample,
                    color_space_override,
                    alpha_interpretation,
                    picture_overrides,
                    auto_tone_map,
                } = demand.source
                {
                    bind(
                        node.id(),
                        Arc::clone(&input_plan),
                        preview_temporal_media_request(
                            asset_id,
                            source_sample,
                            color_space_override,
                            alpha_interpretation,
                            picture_overrides,
                            auto_tone_map,
                            resolution,
                            color,
                            batch.graph().image_scale_requirement(),
                        ),
                        batch.graph().requires_processor_input_service(),
                    )?;
                }
            }
        }
        let routes = node.evaluation().payload();
        let mut media = |media: &TimelineMediaPlan| -> Result<(), PreviewUnavailability> {
            let plan = routes
                .processor_input_plan_for(media.placement, &media.effect_graph)
                .map_err(|error| {
                    PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    )
                })?;
            let required = plan.is_some();
            let plan = match plan {
                Some(plan) => Arc::clone(plan),
                None => Arc::new(
                    node.program()
                        .clip_processor_input_plan(
                            media.placement,
                            node.evaluation().execution_request(),
                        )
                        .map_err(|error| {
                            PreviewUnavailability::failed(
                                PreviewOutputStage::TimelineEvaluation,
                                error.to_string(),
                            )
                        })?,
                ),
            };
            let request =
                preview_timeline_media_request(media, node, closure.root()).map_err(|error| {
                    PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    )
                })?;
            bind(node.id(), plan, request, required)?;
            Ok(())
        };
        for element in &node.evaluation().plan().elements {
            match element {
                TimelineRenderPlanElement::Media(input) => media(input)?,
                TimelineRenderPlanElement::CrossDissolve(transition) => {
                    for input in [&transition.left, &transition.right] {
                        if let TimelineTransitionInputPlan::Media(input) = input {
                            media(input)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(
        super::preview_processor_sources::PreviewProcessorSourceWork::from_node_bindings(
            policy, bindings,
        )
        .with_visual_closure(Arc::clone(closure))
        .with_source_definitions(definitions),
    )
}

impl PreparedPreviewTimelineWork {
    pub(crate) fn sequence_id(&self) -> SequenceId {
        self.closure
            .node(self.closure.root())
            .expect("prepared closure root")
            .sequence_id()
    }
    pub(crate) fn request(&self) -> &TimelineFrameExecutionRequest {
        self.closure
            .node(self.closure.root())
            .expect("prepared closure root")
            .evaluation()
            .execution_request()
    }
    pub(crate) fn is_active(&self) -> bool {
        self.interest.upgrade().is_some() && !self.request().cancellation().is_canceled()
    }
    pub(crate) fn interest(&self) -> std::sync::Weak<PreviewTimelineWorkInterest> {
        self.interest.clone()
    }
    pub(crate) fn bind_cancellation(
        &self,
        cancellation: super::preview_visual_execution_task::VisualExecutionCancellation,
    ) {
        if let Some(interest) = self.interest.upgrade() {
            let _ = interest.cancellation.set(cancellation);
        }
    }
    pub(crate) fn execute(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: Option<&mut super::preview_processor_sources::PreviewProcessorSourceClient<'_>>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    ) -> PreviewTimelineResolution {
        self.execute_prepared(scratch, control, client, None, blocked, None)
    }

    pub(crate) fn execute_with_references(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        fetch_references: Option<&dyn clean_plate::ReferenceMedia>,
    ) -> PreviewTimelineResolution {
        self.execute_prepared(scratch, control, None, inputs, blocked, fetch_references)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_prepared(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: Option<&mut super::preview_processor_sources::PreviewProcessorSourceClient<'_>>,
        inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        fetch_references: Option<&dyn clean_plate::ReferenceMedia>,
    ) -> PreviewTimelineResolution {
        let work = self;
        let closure = &self.closure;
        let root_node = closure.node(closure.root()).expect("prepared closure root");
        let processor_sources =
            match client.as_deref().map(|client| client.snapshot_for_node(root_node)).transpose() {
                Ok(sources) => sources,
                Err(reason) => {
                    return PreviewTimelineResolution::Unavailable {
                        reason: PreviewUnavailability::failed(
                            PreviewOutputStage::TimelineEvaluation,
                            reason,
                        ),
                    }
                }
            };
        let target_resolution = root_node.execution_resolution();
        let color_context = root_node.color_context().clone();
        let sampling = self.sampling;
        let (root, facts) = match execute_preview_closure(
            closure,
            work,
            scratch,
            control,
            client,
            inputs,
            blocked,
            fetch_references,
        ) {
            Ok(output) => output,
            Err(reason) => return PreviewTimelineResolution::Unavailable { reason },
        };
        let PreparedPreviewVisualOutput::Root { elements, resolved_visual_identity } = root else {
            return PreviewTimelineResolution::Unavailable {
                reason: PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "Preview prepared visual execution returned a nested frame for the root",
                ),
            };
        };
        let Some(mut elements) = elements else {
            return PreviewTimelineResolution::Empty;
        };
        if let Some(context) = &work.projection_context {
            let binding = elements.iter_mut().find_map(|element| match element {
                ResolvedPreviewElement::WithAuxiliary { inputs, .. } => inputs.first_mut(),
                _ => None,
            });
            if let Some(binding) = binding {
                binding.projection_context = Some(Arc::clone(context));
            } else if !elements.is_empty() {
                let first = elements.remove(0);
                elements.insert(
                    0,
                    ResolvedPreviewElement::WithAuxiliary {
                        element: Box::new(first),
                        inputs: vec![super::preview_auxiliary::ResolvedPreviewAuxiliaryInputs {
                            graph: mondrian_effects::identity_compiled_effect_graph()
                                .expect("built-in identity compiles"),
                            side: mondrian_renderer::TimelineAuxiliarySide::Element,
                            primary_extent: EffectFrameExtent::new(
                                target_resolution.width,
                                target_resolution.height,
                            ),
                            primary_sampling: sampling,
                            sources: Box::new([]),
                            projection_context: Some(Arc::clone(context)),
                        }]
                        .into_boxed_slice(),
                    },
                );
            }
        }
        let resolved_visual_identity = if work.projection_context.is_some() {
            super::preview_render_cache_identity::canonical_resolved_node_materialization(&elements)
                .ok()
                .and_then(|materialization| {
                    mondrian_renderer::resolved_visual_frame_identity(root_node, materialization)
                        .ok()
                })
        } else {
            resolved_visual_identity
        };
        let cache_key = viewer_preview_cache_key_for_resolved_plan(
            root_node.sequence_id(),
            target_resolution.width,
            target_resolution.height,
            &elements,
            &color_context,
            sampling,
        );
        let approximation = if root_node.evaluation().payload().uses_interactive_approximation() {
            PreviewEffectApproximation::Root
        } else if work.materializes_interactive_approximation() {
            PreviewEffectApproximation::Nested
        } else {
            PreviewEffectApproximation::None
        };
        let cache_reusable = !approximation.is_interactive()
            && viewer_preview_plan_allows_cross_call_reuse(&elements);
        let render_cache_identity = (cache_reusable && work.cache_enabled)
            .then_some(resolved_visual_identity)
            .flatten()
            .map(|visual| {
                TimelineRenderCacheIdentity::for_resolved_visual(
                    visual,
                    target_resolution.width,
                    target_resolution.height,
                    TimelineRenderCacheFormat::LosslessRgba32FloatZstd,
                    mondrian_core::ColorFrameAlphaFormats::ALL,
                    sampling,
                )
            });
        PreviewTimelineResolution::Ready(ResolvedPreviewTimeline {
            plan: ResolvedPreviewPlan {
                processor_sources,
                working: None,
                sampling,
                cpu_materialization_active_bytes: work.materialization_bytes,
                elements,
                cache_key,
                cache_reusable,
                approximation,
                color_context,
                render_cache_identity,
            },
            facts,
            #[cfg(test)]
            semantic_trace: work.semantic_trace.clone(),
        })
    }
}

fn execute_preview_closure(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    work: &PreparedPreviewTimelineWork,
    scratch: &RefCell<TimelineCompositeScratch>,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    client: Option<&mut super::preview_processor_sources::PreviewProcessorSourceClient<'_>>,
    inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
    blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    fetch_references: Option<&dyn clean_plate::ReferenceMedia>,
) -> Result<
    (
        PreparedPreviewVisualOutput,
        Vec<PreviewTimelineExecutionFact>,
    ),
    PreviewUnavailability,
> {
    let sources = &work.sources;
    let reference_titles = RefCell::new(
        mondrian_renderer::BasicTitleRasterizer::with_cache_budget(1, 0),
    );
    let mut admitted_media = |demand: PreviewTimelineMediaRequest| match sources.media.get(&demand)
    {
        Some(PreviewTimelineMediaFrame::Ready(frame)) => {
            PreviewTimelineMediaFrame::Ready(frame.clone())
        }
        _ => PreviewTimelineMediaFrame::Unavailable {
            reason: PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                "prepared media execution requested an input outside its ready closure",
            ),
        },
    };
    let mut admitted_title =
        |demand: PreviewTimelineTitleRequest| match sources.titles.get(&demand.identity()) {
            Some(PreviewTimelineTitleFrame::Ready(frame)) => {
                PreviewTimelineTitleFrame::Ready(frame.clone())
            }
            _ => PreviewTimelineTitleFrame::Unavailable {
                reason: PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "prepared title execution requested an input outside its ready closure",
                ),
            },
        };
    let mut adapter = PreviewTimelineExecutionAdapter {
        closure,
        sources,
        media_frame: &mut admitted_media,
        title_frame: &mut admitted_title,
        scratch,
        control,
        processor_client: client,
        processor_inputs: inputs,
        blocked,
        temporal_gpu_input_lease: work.temporal_gpu_input_lease.get(),
        plates: Some(&work.plates),
        fetch_references,
        reference_titles: &reference_titles,
        facts: Vec::new(),
    };
    let root = match execute_prepared_visual_closure(closure, &mut adapter) {
        Ok(root) => root,
        Err(PreparedVisualExecutionError::Adapter(PreviewTimelineAbort::Pending { .. })) => {
            return Err(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                "prepared graph requested an unresolved input after source readiness",
            ));
        }
        Err(PreparedVisualExecutionError::Adapter(PreviewTimelineAbort::Unavailable(reason))) => {
            return Err(reason);
        }
        Err(PreparedVisualExecutionError::Structure(error)) => {
            return Err(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                format!("Preview prepared visual execution failed closed: {error}"),
            ));
        }
    };
    Ok((root, adapter.facts))
}

#[derive(Clone, Copy)]
struct PreviewTimelineGraph<'a> {
    programs: &'a RefCell<PreparedVisualProgramCache>,
    scratch: &'a RefCell<TimelineCompositeScratch>,
    dependency_observer:
        Option<&'a crate::app::preview_visual_dependencies::PreviewVisualDependencyObserver>,
    generation: u64,
    cancellation: &'a ExecutionCancellationToken,
    author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
    heterogeneous_graph_budget: EffectGraphExecutionBudget,
}

impl<'a> PreviewTimelineGraph<'a> {
    fn resolve_program(
        self,
        sequence: &Sequence,
    ) -> Result<PreparedVisualProgramBinding, PreviewUnavailability> {
        let binding = match self.author_snapshot {
            Some(author_snapshot) => self
                .programs
                .borrow_mut()
                .bind_author_snapshot(author_snapshot, sequence)
                .map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "Sequence {} visual-program binding failed: {error}",
                            sequence.id
                        ),
                    )
                })?,
            None => {
                let program = self.programs.borrow_mut().prepare(sequence).map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "Sequence {} visual-program preparation failed: {error}",
                            sequence.id
                        ),
                    )
                })?;
                PreparedVisualProgramBinding::checked(sequence, program).map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    )
                })?
            }
        };
        if let Some(observer) = self.dependency_observer {
            observer.observe(Arc::clone(binding.program()));
            if !observer.is_healthy() {
                return Err(PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    "Preview visual dependency observer is unavailable",
                ));
            }
        }
        Ok(binding)
    }

    fn evaluate(
        self,
        program: &Arc<mondrian_renderer::PreparedVisualProgram>,
        invocation: PreparedVisualFrameInvocation<'_>,
        title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
        grain_binding: &mut Option<&mut PreviewGrainGraphBinder<'_>>,
        grain_abort: &mut Option<PreviewTimelineAbort>,
    ) -> Result<PreparedVisualFrameEvaluation<()>, PreviewUnavailability> {
        let position = invocation.position;
        let extent =
            EffectFrameExtent::new(invocation.resolution.width, invocation.resolution.height);
        let request = TimelineFrameExecutionRequest::new(
            TimelineEvaluationRequest::preview(position, invocation.preview_resolution_scale),
            self.generation,
            mondrian_effects::EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            self.cancellation.clone(),
        )
        .with_title_assets(title_assets);
        let mut scratch = self.scratch.borrow_mut();
        let bind =
            |media: &TimelineMediaPlan,
             clip_time,
             graph,
             color_session: &mut mondrian_renderer::RenderCpuColorExecutionSession| {
                let Some(binder) = grain_binding.as_deref_mut() else {
                    return Ok(graph);
                };
                binder(
                    PreviewGrainGraphBinding {
                        program,
                        media,
                        clip_time,
                        color_context: invocation.color_context,
                        color_session,
                    },
                    graph,
                )
                .map_err(|abort| {
                    *grain_abort = Some(abort);
                    "fixed source calibration did not bind".to_owned()
                })
            };
        let prepared = match invocation.target {
            PreparedVisualFrameTarget::Sequence => {
                scratch.prepare_timeline_frame_execution_with_media_binding(program, request, bind)
            }
            PreparedVisualFrameTarget::AuxiliaryClip(sample) => scratch
                .prepare_auxiliary_clip_frame_execution_with_media_binding(
                    program, request, sample, bind,
                ),
            PreparedVisualFrameTarget::ClipEffectInput(input) => {
                let input = input.with_program(program).map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    )
                })?;
                scratch.prepare_clip_effect_input_frame_execution_with_media_binding(
                    program, request, &input, bind,
                )
            }
        }
        .map_err(|error| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "Sequence {} frame {} execution preparation failed closed: {error}",
                    program.sequence_id(),
                    position.frame.max(0)
                ),
            )
        })?;
        scratch
            .admit_cpu_active_working_set(
                prepared.source_coverage_bytes(),
                TimelineCpuCompositePrecision::Float32,
            )
            .map_err(|error| {
                PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    format!(
                        "Sequence {} temporal source coverage exceeds the Preview CPU grant: {error}",
                        program.sequence_id()
                    ),
                )
            })?;
        Ok(PreparedVisualFrameEvaluation::new(prepared, ()))
    }
}

enum PreparedPreviewVisualOutput {
    Root {
        elements: Option<Vec<ResolvedPreviewElement>>,
        resolved_visual_identity: Option<mondrian_renderer::ResolvedVisualFrameIdentity>,
    },
    Nested(MediaPreviewFrame),
}

struct PreviewTimelineExecutionAdapter<'a, 'control, 'client, 'input, MediaFrame, TitleFrame> {
    closure: &'a PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    sources: &'a PreviewSourcePreparation,
    media_frame: &'a mut MediaFrame,
    title_frame: &'a mut TitleFrame,
    scratch: &'a RefCell<TimelineCompositeScratch>,
    facts: Vec<PreviewTimelineExecutionFact>,
    control: &'a mut mondrian_effects::EffectProcessorControl<'control>,
    processor_client:
        Option<&'a mut super::preview_processor_sources::PreviewProcessorSourceClient<'client>>,
    processor_inputs: Option<&'a mut mondrian_renderer::TimelineProcessorInputExecution<'input>>,
    blocked: &'a mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    temporal_gpu_input_lease: Option<&'a Arc<mondrian_playback::ViewerFrameWorkLease>>,
    plates: Option<&'a clean_plate::Plan>,
    fetch_references: Option<&'a dyn clean_plate::ReferenceMedia>,
    reference_titles: &'a RefCell<mondrian_renderer::BasicTitleRasterizer>,
}

type PreviewNodeInputs<'a> = PreparedVisualExecutionNodeInputs<
    'a,
    PreparedTimelinePreviewEffectRoutes,
    PreparedPreviewVisualOutput,
>;

impl<MediaFrame, TitleFrame> PreparedVisualExecutionAdapter<PreparedTimelinePreviewEffectRoutes>
    for PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    type Output = PreparedPreviewVisualOutput;
    type Error = PreviewTimelineAbort;

    fn materialize_node(
        &mut self,
        inputs: PreviewNodeInputs<'_>,
    ) -> Result<Self::Output, Self::Error> {
        self.control.check().map_err(|_| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineEvaluation,
                "prepared Timeline execution was stopped",
            ))
        })?;
        let node = inputs.node();
        let plates = clean_plate::reduce_node(self, &inputs)?;
        let resolved = resolve_prepared_visual_node(self, &inputs, &plates)?;
        let resolved_visual_identity =
            super::preview_render_cache_identity::canonical_resolved_node_materialization(
                resolved.as_deref().unwrap_or_default(),
            )
            .ok()
            .and_then(|materialization| {
                mondrian_renderer::resolved_visual_frame_identity(node, materialization).ok()
            });
        if node.clip_effect_input().is_some() {
            let mut resolved =
                resolved.ok_or_else(|| history_error("historical input is pending"))?;
            if resolved.len() != 1 {
                return Err(history_error("historical input requires one source layer"));
            }
            return materialize_preview_effect_input(
                node,
                &resolved.remove(0),
                resolved_visual_identity,
                self.scratch,
                &mut self.facts,
                self.control,
            )
            .map(PreparedPreviewVisualOutput::Nested);
        }
        if inputs.is_root() {
            return Ok(PreparedPreviewVisualOutput::Root {
                elements: resolved,
                resolved_visual_identity,
            });
        }
        let parent_working_color_space = inputs
            .inbound_binding()
            .map(|binding| binding.parent_working_color_space())
            .or_else(|| {
                let (parent, _) = inputs.inbound_auxiliary()?;
                inputs
                    .closure()
                    .node(parent)
                    .map(|node| node.color_context().working_color_space())
            })
            .ok_or_else(|| {
                PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    format!(
                        "prepared nested visual node {} has no inbound binding",
                        node.id().index()
                    ),
                ))
            })?;
        let owner = node.evaluation().execution_request();
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            owner.generation(),
            owner.continuity(),
            owner.cancellation().clone(),
        );
        let cpu = self.scratch.borrow().cpu_visual_execution_lease();
        let mut sources = self.processor_client.as_deref_mut().map(|client| {
            super::preview_processor_sources::PreviewTimelineProcessorSources::new(
                client,
                Some(node),
                cpu,
            )
        });
        let mut processor_inputs = sources.as_mut().map(|sources| {
            mondrian_renderer::TimelineProcessorInputExecution::with_sources(authority, sources)
        });
        let approximate = node.evaluation().payload().uses_interactive_approximation();
        let ordered = self.scratch.borrow().has_sequential_render();
        let scope = node.sequential_render_scope();
        let materialize = |control: &mut mondrian_effects::EffectProcessorControl<'_>| {
            materialize_prepared_nested_node(
                node.sequence_id(),
                node.author_resolution(),
                node.frame(),
                node.execution_resolution(),
                node.materialization_contract(),
                parent_working_color_space,
                node.color_context().clone(),
                resolved.unwrap_or_default(),
                resolved_visual_identity,
                self.scratch,
                &mut self.facts,
                control,
                processor_inputs.as_mut(),
                self.blocked,
            )
        };
        let frame = if approximate {
            let scope = scope.ok_or_else(|| {
                PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "interactive approximation requires a current sample",
                ))
            })?;
            self.control.with_interactive_preview_in_scope(scope, materialize)?
        } else if ordered {
            let previous = self.control.sequential_scope().clone();
            self.control.bind_sequential_scope(scope.unwrap_or_default());
            let result = materialize(self.control);
            self.control.bind_sequential_scope(previous);
            result?
        } else {
            materialize(self.control)?
        };
        Ok(PreparedPreviewVisualOutput::Nested(frame))
    }
}

fn history_error(detail: impl Into<String>) -> PreviewTimelineAbort {
    PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
        PreviewOutputStage::TimelineComposite,
        detail,
    ))
}

fn materialize_preview_effect_input(
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    element: &ResolvedPreviewElement,
    identity: Option<mondrian_renderer::ResolvedVisualFrameIdentity>,
    scratch: &RefCell<TimelineCompositeScratch>,
    facts: &mut Vec<PreviewTimelineExecutionFact>,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<MediaPreviewFrame, PreviewTimelineAbort> {
    let resolved = std::slice::from_ref(element);
    let mut bindings = Vec::new();
    collect_auxiliary_bindings(element, &mut bindings);
    let color = node.color_context();
    let resolution = node.execution_resolution();
    let sampling = node
        .materialization_contract()
        .image_sampling(resolution)
        .map_err(|error| history_error(error.to_string()))?;
    let plan_identity = viewer_preview_cache_key_for_resolved_plan(
        node.sequence_id(),
        resolution.width,
        resolution.height,
        resolved,
        color,
        sampling,
    )
    .plan_identity;
    let mut color_diagnostics = Vec::new();
    let mut stage_diagnostics = RenderColorStageDiagnostics::default();
    let mut scratch = scratch.borrow_mut();
    let auxiliary = super::preview_auxiliary::prepare_auxiliary_rasters(
        &bindings,
        &mut scratch,
        control,
        &mut color_diagnostics,
        &mut stage_diagnostics,
    )
    .map_err(|error| history_error(error.to_string()))?;
    let rasters = auxiliary.iter().map(|set| set.inputs()).collect::<Vec<_>>();
    let bindings = auxiliary
        .iter()
        .zip(&rasters)
        .map(|(set, rasters)| {
            mondrian_renderer::TimelineAuxiliaryInputs::new(
                &set.binding.graph,
                set.binding.primary_extent,
                rasters,
            )
        })
        .collect::<Vec<_>>();
    let (source, graph, frame_seed, transform) = match element.without_auxiliary() {
        ResolvedPreviewElement::Media { frame, effect_graph, frame_seed, transform, .. } => {
            let prepared = frame
                .working_frame_with_session(scratch.color_execution_mut())
                .map_err(|error| history_error(error.to_string()))?;
            if let Some(diagnostics) = prepared.color_diagnostics {
                color_diagnostics.push(diagnostics);
            }
            stage_diagnostics.accumulate(prepared.stage_diagnostics);
            (prepared.frame, effect_graph, *frame_seed, *transform)
        }
        ResolvedPreviewElement::SolidColor(layer) => {
            let source = scratch
                .materialize_effect_input_solid(
                    resolution,
                    sampling,
                    layer.color,
                    color.working_color_space(),
                    control,
                )
                .map_err(|error| history_error(error.to_string()))?;
            (
                source,
                &layer.effect_graph,
                layer.frame_seed,
                layer.transform,
            )
        }
        _ => {
            return Err(history_error(
                "historical input has an unsupported source layer",
            ))
        }
    };
    let output = scratch
        .execute_clip_effect_input(
            &source,
            graph,
            frame_seed,
            transform,
            mondrian_renderer::TimelineEffectColorRuntime::new(
                color.engine(),
                color.working_color_space(),
                sampling,
            )
            .with_auxiliary_inputs(&bindings),
            control,
        )
        .map_err(|error| history_error(format!("{error:?}")))?;
    facts.extend(color_diagnostics.into_iter().map(PreviewTimelineExecutionFact::ColorTransform));
    facts.push(PreviewTimelineExecutionFact::ColorStage(stage_diagnostics));
    let descriptor = output.descriptor();
    let actual = Resolution { width: descriptor.width, height: descriptor.height };
    let frame_identity = nested_preview_frame_identity(
        node.sequence_id(),
        frame_seed,
        actual,
        plan_identity,
        color.working_color_space(),
        &output,
    );
    let temporal_picture = match element.without_auxiliary() {
        ResolvedPreviewElement::Media { frame, .. } if graph.graph().is_identity() => {
            frame.temporal_picture().cloned()
        }
        _ => None,
    };
    Ok(MediaPreviewFrame::from_working(
        output,
        actual,
        frame_identity,
        resolved_preview_presentation_quality(resolved),
        resolved_preview_decode_execution(resolved),
    )
    .with_temporal_picture(temporal_picture)
    .with_render_cache_source_fingerprint(identity.map(|value| value.digest()))
    .with_cross_call_reuse(viewer_preview_plan_allows_cross_call_reuse(resolved)))
}

fn prepared_visual_node<T>(
    closure: &PreparedVisualFrameClosure<T>,
    node_id: PreparedVisualFrameNodeId,
) -> Result<&PreparedVisualFrameNode<T>, PreviewTimelineAbort> {
    closure.node(node_id).ok_or_else(|| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
            PreviewOutputStage::TimelineEvaluation,
            format!(
                "prepared visual closure references missing node {}",
                node_id.index()
            ),
        ))
    })
}

fn prepared_nested_child<T>(
    closure: &PreparedVisualFrameClosure<T>,
    parent_id: PreparedVisualFrameNodeId,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
) -> Result<PreparedVisualFrameNodeId, PreviewTimelineAbort> {
    let parent = prepared_visual_node(closure, parent_id)?;
    parent.nested_child(placement, sample).ok_or_else(|| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
            PreviewOutputStage::TimelineEvaluation,
            format!(
                "prepared visual closure has no {sample:?} child binding for Clip {}",
                placement.clip_id
            ),
        ))
    })
}

fn prepared_preview_nested_output<'a>(
    inputs: &'a PreviewNodeInputs<'_>,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
) -> Result<&'a MediaPreviewFrame, PreviewTimelineAbort> {
    match inputs.nested_output(placement, sample) {
        Some(PreparedPreviewVisualOutput::Nested(frame)) => Ok(frame),
        Some(PreparedPreviewVisualOutput::Root { .. }) => Err(PreviewTimelineAbort::Unavailable(
            PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "prepared visual child for Clip {} returned a root plan",
                    placement.clip_id
                ),
            ),
        )),
        None => Err(PreviewTimelineAbort::Unavailable(
            PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "prepared visual child output is unavailable for Clip {} ({sample:?})",
                    placement.clip_id
                ),
            ),
        )),
    }
}

#[derive(Clone)]
struct PreparedPreviewTemporalLayer {
    frame: MediaPreviewFrame,
}

struct ResolvedPreviewTemporalSource {
    tile: EffectFrameTileF32,
    logical_resolution: Resolution,
    source_to_display_affine: [f32; 6],
    identity: PreviewSemanticIdentity,
    presentation_quality: FramePresentationQuality,
    decode_execution: PreviewDecodeExecutionSummary,
    cross_call_reusable: bool,
}

// Keep resolved tile metadata inline. Boxing Ready would allocate for every
// temporal source demand solely to shrink this short-lived selection status.
#[allow(clippy::large_enum_variant)]
enum PreviewTemporalSourceResolution {
    Ready(ResolvedPreviewTemporalSource),
    Pending,
}

struct ReadyPreviewTemporalBatch {
    batch_index: usize,
    prepared: PreparedTemporalFrameSet,
    auxiliary: Option<mondrian_effects::PreparedTemporalAuxiliarySet>,
    history: Vec<mondrian_renderer::temporal_gpu::ViewerTemporalHistory>,
    logical_resolution: Resolution,
    source_to_display_affine: [f32; 6],
    presentation_quality: FramePresentationQuality,
    decode_execution: PreviewDecodeExecutionSummary,
    cross_call_reusable: bool,
}

fn bind_ready_preview_domains(
    closure: &mut PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    sources: &PreviewSourcePreparation,
) -> Result<(), PreviewUnavailability> {
    let blocked = |error: mondrian_renderer::TimelineTemporalPreparationError| {
        PreviewUnavailability::blocked(PreviewOutputStage::InputAdaptation, error.to_string())
    };
    closure
        .bind_temporal_media_image_domains(|node, batch| {
            preview_temporal_media_image_domain(node, batch, sources)
        })
        .map_err(blocked)?;
    closure.bind_temporal_title_images(|node, input| {
        input.source_samples().map(|(_, title)| {
            let request = preview_timeline_title_request(input.materialization_contract(), title,
                input.producer_resolution(), node.color_context().working_color_space());
            match sources.titles.get(&request.identity()) {
                Some(PreviewTimelineTitleFrame::Ready(raster)) => Ok(raster.clone()),
                _ => Err(mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                    clip_id: input.title().placement.clip_id,
                    reason: "original prepared title replies do not cover the frozen source wave".into(),
                }),
            }
        }).collect()
    }).map_err(blocked)
}

fn preview_temporal_media_image_domain(
    node: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    input: &mondrian_renderer::PreparedTimelineTemporalMediaInput,
    sources: &PreviewSourcePreparation,
) -> Result<
    (EffectFrameExtent, mondrian_core::ImageSampling),
    mondrian_renderer::TimelineTemporalPreparationError,
> {
    let media = input.media();
    let invalid =
        |reason: &str| mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
            clip_id: media.placement.clip_id,
            reason: reason.into(),
        };
    let mut selected = None;
    for (_, source) in input.source_samples() {
        let TimelineTemporalSource::Media {
            asset_id,
            source_sample,
            color_space_override,
            alpha_interpretation,
            picture_overrides,
            auto_tone_map,
        } = source
        else {
            return Err(invalid(
                "frozen Media program contains a different source kind",
            ));
        };
        let request = preview_temporal_media_request(
            *asset_id,
            *source_sample,
            *color_space_override,
            *alpha_interpretation,
            *picture_overrides,
            *auto_tone_map,
            node.execution_resolution(),
            node.color_context(),
            media.effect_graph.image_scale_requirement(),
        );
        let Some(PreviewTimelineMediaFrame::Ready(frame)) = sources.media.get(&request) else {
            return Err(invalid(
                "temporal image-domain binding requires its original Ready sources",
            ));
        };
        let domain = frame.cpu_image_domain().ok_or_else(|| {
            invalid("selected temporal source representation has no CPU working image domain")
        })?;
        if selected.replace(domain).is_some_and(|previous| previous != domain) {
            return Err(invalid(
                "temporal source image domains vary across selected samples",
            ));
        }
    }
    selected.ok_or_else(|| invalid("frozen Media program has no source image metadata"))
}

fn prepare_preview_temporal_auxiliary<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
    batch: &TimelineTemporalDemandBatch,
    plates: &clean_plate::ResolvedPlates,
    history: &mut Vec<mondrian_renderer::temporal_gpu::ViewerTemporalHistory>,
    mut observe_fixed_picture: impl FnMut(&MediaPreviewFrame),
) -> Result<Option<mondrian_effects::PreparedTemporalAuxiliarySet>, PreviewTimelineAbort> {
    let demands = batch.auxiliary_demands();
    if demands.is_empty() {
        return Ok(None);
    }
    let node = inputs.node();
    let request = batch.execution_request();
    let mut resolved = Vec::with_capacity(demands.demands().len());
    let refused = |detail: String| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
            PreviewOutputStage::InputAdaptation,
            detail,
        ))
    };
    let mut bytes = 0u64;
    let mut plate_identity =
        PreviewSemanticIdentityBuilder::new(b"mondrian.preview.temporal-clean-plate.v1");
    let mut has_plate = false;
    let mut scratch = execution.scratch.borrow_mut();
    batch.visit_auxiliary_demands(
        |key, graph, demand| {
            let frame = if key.address == PreparedVisualAuxiliaryAddress::CleanPlate {
                let frame = plates.get(&key).ok_or_else(|| {
                    refused(format!(
                        "temporal Clean Plate has no reduced reference window: {key:?}"
                    ))
                })?;
                has_plate = true;
                key.hash(&mut plate_identity);
                frame.identity().hash(&mut plate_identity);
                observe_fixed_picture(frame);
                Some(frame)
            } else if let Some(frame) = ready_fixed_grain_picture(execution.sources, node, key)
                .map_err(PreviewTimelineAbort::Unavailable)?
            {
                observe_fixed_picture(frame);
                Some(frame)
            } else if let Some(asset_request) = temporal_preview_asset_request(node, key)
                .map_err(PreviewTimelineAbort::Unavailable)?
            {
                let plan = execution.sources.auxiliary.get(&asset_request).ok_or_else(|| {
                    refused(format!("temporal auxiliary has no source plan: {key:?}"))
                })?;
                match &plan.media_request {
                    Some(media) => match execution.sources.media.get(media) {
                        Some(PreviewTimelineMediaFrame::Ready(frame))
                            if frame.presentation_quality() == FramePresentationQuality::Ready
                                && frame.source_key() == Some(&plan.validated_key) =>
                        {
                            Some(frame)
                        }
                        _ => {
                            return Err(refused(format!(
                                "temporal auxiliary has no exact ready Asset: {key:?}"
                            )))
                        }
                    },
                    None if plan.time.source_sample.is_none() => None,
                    None => {
                        return Err(refused(format!(
                            "temporal auxiliary Asset lost its decode: {key:?}"
                        )))
                    }
                }
            } else {
                let (_, child) = prepared_auxiliary_visual_evidence(inputs.closure(), node, key)
                    .map_err(PreviewTimelineAbort::Unavailable)?;
                match (child, inputs.auxiliary_output(key)) {
                    (None, _) => None,
                    (Some(_), Some(PreparedPreviewVisualOutput::Nested(frame))) => Some(frame),
                    _ => {
                        return Err(refused(format!(
                            "temporal auxiliary has no materialized child: {key:?}"
                        )))
                    }
                }
            };
            let primary = (request.frame_extent(), request.sampling());
            let source_domain =
                frame.and_then(MediaPreviewFrame::cpu_image_domain).unwrap_or(primary);
            let spec = graph
                .auxiliary_inputs()
                .iter()
                .find(|spec| spec.slot() == key.slot)
                .ok_or_else(|| refused(format!("temporal auxiliary lost slot: {key:?}")))?;
            let ((extent, sampling), _) =
                mondrian_renderer::timeline_auxiliary_registration_geometry(
                    spec.role(),
                    primary,
                    source_domain,
                );
            if matches!(
                key.address,
                mondrian_renderer::PreparedVisualAuxiliaryAddress::InputHistory(_)
            ) && source_domain == (extent, sampling)
                && let Some(picture) = frame.and_then(MediaPreviewFrame::temporal_picture)
            {
                history.push(mondrian_renderer::temporal_gpu::ViewerTemporalHistory {
                    context_time: demand.context_time(),
                    slot: demand.slot(),
                    picture: Arc::clone(&picture.device),
                });
            }
            bytes = u64::from(extent.width())
                .checked_mul(u64::from(extent.height()))
                .and_then(|pixels| pixels.checked_mul(32))
                .and_then(|charge| bytes.checked_add(charge))
                .ok_or_else(|| refused("temporal auxiliary byte count overflowed".to_owned()))?;
            scratch
                .admit_cpu_active_working_set(
                    bytes,
                    mondrian_renderer::TimelineCpuCompositePrecision::Float32,
                )
                .map_err(|error| refused(error.to_string()))?;
            let frame = frame
                .map(|frame| frame.working_frame_with_session(scratch.color_execution_mut()))
                .transpose()
                .map_err(|error| refused(error.to_string()))?;
            let registered = mondrian_renderer::register_timeline_auxiliary_raster(
                frame.as_ref().map(|frame| &frame.frame),
                extent,
                sampling,
                node.color_context().working_color_space(),
                execution.control,
            )
            .map_err(|error| refused(error.to_string()))?;
            let view = mondrian_renderer::timeline_auxiliary_frame_view(&registered);
            let raster = mondrian_effects::EffectFloatFrame::from_pixels(
                view.extent(),
                view.format(),
                view.sampling(),
                view.pixels().to_vec(),
            )
            .map_err(|error| refused(error.to_string()))?;
            resolved.push((
                demand.request(demands.generation(), extent, sampling),
                raster,
            ));
            Ok(())
        },
        |demand| {
            refused(format!(
                "temporal auxiliary slot {} at {:?} has no binding",
                demand.slot(),
                demand.context_time()
            ))
        },
    )?;
    mondrian_effects::PreparedTemporalAuxiliarySet::prepare(
        EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(if has_plate {
            plate_identity.finish_identity().semantic_fingerprint()
        } else {
            [0; 32]
        }),
        demands.generation(),
        resolved,
    )
    .map(Some)
    .map_err(|error| refused(error.to_string()))
}

fn resolve_preview_temporal_batches<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
    batches: &[TimelineTemporalDemandBatch],
    plates: &clean_plate::ResolvedPlates,
) -> Result<HashMap<TimelineClipExecutionRef, PreparedPreviewTemporalLayer>, PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    let node_id = inputs.node().id();
    let (materialization, target_resolution, color_context) = {
        let node = prepared_visual_node(execution.closure, node_id)?;
        (
            node.materialization_contract(),
            node.execution_resolution(),
            node.color_context().clone(),
        )
    };
    let mut ready_batches = Vec::with_capacity(batches.len());
    let mut pending_sources = 0usize;
    let mut first_pending_clip = None;

    for (batch_index, batch) in batches.iter().enumerate() {
        let mut resolved = Vec::with_capacity(batch.source_demands().len());
        let mut logical_resolution = None;
        let mut source_to_display_affine = None;
        let mut presentation_quality = FramePresentationQuality::Ready;
        let mut decode_execution = PreviewDecodeExecutionSummary::default();
        let mut cross_call_reusable = batch.graph().output_cache_enabled();
        let mut identity =
            PreviewSemanticIdentityBuilder::new(b"mondrian.preview.temporal-source.v1");
        batch.placement().hash(&mut identity);
        batch.graph().semantic_fingerprint().hash(&mut identity);
        color_context.working_color_space().hash(&mut identity);
        let mut batch_pending = false;

        for demand in batch.source_demands() {
            demand.effect_request.hash(&mut identity);
            match resolve_preview_temporal_source(
                execution,
                inputs,
                materialization,
                target_resolution,
                &color_context,
                demand,
                batch.graph().image_scale_requirement(),
            )? {
                PreviewTemporalSourceResolution::Pending => {
                    batch_pending = true;
                    pending_sources = pending_sources.saturating_add(1);
                    first_pending_clip.get_or_insert(batch.placement().clip_id);
                }
                PreviewTemporalSourceResolution::Ready(source) => {
                    source.identity.hash(&mut identity);
                    if logical_resolution
                        .replace(source.logical_resolution)
                        .is_some_and(|previous| previous != source.logical_resolution)
                    {
                        return Err(PreviewTimelineAbort::Unavailable(
                            PreviewUnavailability::blocked(
                                PreviewOutputStage::TimelineEvaluation,
                                format!(
                                    "Clip {} temporal requests resolved with inconsistent logical extents",
                                    batch.placement().clip_id
                                ),
                            ),
                        ));
                    }
                    if source_to_display_affine
                        .replace(source.source_to_display_affine)
                        .is_some_and(|previous| previous != source.source_to_display_affine)
                    {
                        return Err(PreviewTimelineAbort::Unavailable(
                            PreviewUnavailability::blocked(
                                PreviewOutputStage::InputAdaptation,
                                "temporal source picture mapping varies across selected samples",
                            ),
                        ));
                    }
                    if source.presentation_quality == FramePresentationQuality::Degraded {
                        presentation_quality = FramePresentationQuality::Degraded;
                    }
                    decode_execution.accumulate(source.decode_execution);
                    cross_call_reusable &= source.cross_call_reusable;
                    resolved.push((demand.effect_request, source.tile));
                }
            }
        }
        if batch_pending {
            continue;
        }
        let source_identity = EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
            identity.finish_identity().semantic_fingerprint(),
        );
        let prepared = PreparedTemporalFrameSet::prepare(
            source_identity,
            batch.effect_demands().clone(),
            resolved,
        )
        .map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineComposite,
                format!("Preview temporal frame set is invalid: {error}"),
            ))
        })?;
        let mut history = Vec::new();
        let auxiliary = prepare_preview_temporal_auxiliary(
            execution,
            inputs,
            batch,
            plates,
            &mut history,
            |frame| {
                cross_call_reusable &= frame.permits_cross_call_reuse();
                if batch.source_demands().is_empty() {
                    logical_resolution = Some(frame.logical_resolution());
                    source_to_display_affine = Some(frame.source_to_display_affine());
                    decode_execution.accumulate(frame.decode_execution());
                }
            },
        )?;
        ready_batches.push(ReadyPreviewTemporalBatch {
            batch_index,
            prepared,
            auxiliary,
            history,
            logical_resolution: logical_resolution.unwrap_or(target_resolution),
            source_to_display_affine: source_to_display_affine
                .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            presentation_quality,
            decode_execution,
            cross_call_reusable,
        });
    }

    if pending_sources > 0 {
        let Some(clip_id) = first_pending_clip else {
            return Err(PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    "temporal pending accounting lost its Clip identity",
                ),
            ));
        };
        return Err(PreviewTimelineAbort::Pending {
            dependency: PreviewTimelinePendingDependency::Temporal { clip_id, pending_sources },
        });
    }

    let mut layers = HashMap::with_capacity(ready_batches.len());
    for mut ready in ready_batches {
        let batch = &batches[ready.batch_index];
        let node = inputs.node();
        let plan = batch
            .graph()
            .requires_processor_input_service()
            .then(|| {
                node.program()
                    .clip_processor_input_plan(
                        batch.placement(),
                        node.evaluation().execution_request(),
                    )
                    .and_then(|plan| {
                        if let Some(domain) = batch.title_image_domain() {
                            plan.with_title_image_domain(domain)
                        } else {
                            Ok(plan)
                        }
                    })
            })
            .transpose()
            .map_err(|error| {
                PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineComposite,
                    error.to_string(),
                ))
            })?;
        let mut scratch = execution.scratch.borrow_mut();
        let cpu = scratch.cpu_visual_execution_lease();
        let owner = node.evaluation().execution_request();
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            owner.generation(),
            owner.continuity(),
            owner.cancellation().clone(),
        );
        let mut sources = execution.processor_client.as_deref_mut().map(|client| {
            super::preview_processor_sources::PreviewTimelineProcessorSources::new(
                client,
                Some(node),
                cpu,
            )
        });
        let mut processor_inputs = sources.as_mut().map(|sources| {
            mondrian_renderer::TimelineProcessorInputExecution::with_sources(authority, sources)
        });
        let mut run = |control: &mut mondrian_effects::EffectProcessorControl<'_>| {
            if let Some(auxiliary) = &mut ready.auxiliary {
                scratch.execute_temporal_batch_with_auxiliary(
                    batch,
                    &mut ready.prepared,
                    auxiliary,
                    control,
                )
            } else {
                scratch.execute_prepared_temporal_batch_with_control(
                    batch,
                    &mut ready.prepared,
                    control,
                )
            }
        };
        let result = if let (Some(plan), Some(inputs)) = (plan.as_ref(), processor_inputs.as_mut())
        {
            inputs
                .with_clip_inputs(
                    plan,
                    None,
                    color_context.working_color_space(),
                    execution.control,
                    run,
                )
                .map_err(|error| {
                    PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineComposite,
                        error.to_string(),
                    ))
                })?
        } else {
            run(execution.control)
        };
        let output = result.map_err(|error| {
            let exclusive_instance_wait =
                if let mondrian_effects::EffectTemporalExecutionError::CustomProcessor(source) =
                    &error
                {
                    *execution.blocked = source.processor_blocked().map(Arc::clone);
                    source.exclusive_instance_wait()
                } else {
                    None
                };
            PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineComposite,
                    format!(
                        "Clip {} temporal Effect execution failed: {error}",
                        batch.placement().clip_id
                    ),
                )
                .with_exclusive_instance_wait(exclusive_instance_wait),
            )
        })?;
        let tile = output.tile();
        if tile.roi() != tile.frame_extent().full_frame_roi() {
            return Err(PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineComposite,
                    "Preview temporal execution did not produce a full-frame result",
                ),
            ));
        }
        let identity = output.cache_identity().ok_or_else(|| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineComposite,
                "Preview temporal Clip output has no complete source identity",
            ))
        })?;
        let tile = output.into_tile();
        let temporal_picture =
            execution.temporal_gpu_input_lease.filter(|_| plan.is_none()).and_then(|lease| {
                let schedule = batch.execution().plan_gpu_execution().ok()?;
                let picture = mondrian_renderer::temporal_gpu::ViewerTemporalPicture::prepare(
                    schedule,
                    ready.prepared,
                    ready.auxiliary,
                    ready.history,
                )
                .ok()?;
                Some(super::preview_media_frame::PreviewTemporalPicture {
                    device: Arc::new(picture),
                    lease: Arc::clone(lease),
                })
            });
        let frame = MediaPreviewFrame::from_working(
            CpuColorFrame::working_with_bilinear_projection(WorkingRgbaF32Frame {
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                sampling: tile.sampling(),
                width: tile.frame_extent().width(),
                height: tile.frame_extent().height(),
                data: tile.try_into_pixels().unwrap_or_else(|shared| shared.pixels().to_vec()),
                color_space: color_context.working_color_space(),
            }),
            ready.logical_resolution,
            PreviewSemanticIdentity::from_complete_fingerprint(identity),
            ready.presentation_quality,
            ready.decode_execution,
        )
        .with_temporal_picture(temporal_picture)
        .with_cross_call_reuse(ready.cross_call_reusable)
        .with_source_to_display_affine(ready.source_to_display_affine);
        if layers
            .insert(batch.placement(), PreparedPreviewTemporalLayer { frame })
            .is_some()
        {
            return Err(PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineEvaluation,
                    format!(
                        "Clip {} produced more than one temporal execution batch",
                        batch.placement().clip_id
                    ),
                ),
            ));
        }
    }
    Ok(layers)
}

fn resolve_preview_temporal_source<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    target_resolution: Resolution,
    color_context: &ProgramColorContext,
    demand: &TimelineTemporalSourceDemand,
    image_scale_requirement: mondrian_effects::EffectImageScaleRequirement,
) -> Result<PreviewTemporalSourceResolution, PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    match &demand.source {
        TimelineTemporalSource::BasicTitle { title } => {
            let domain = inputs
                .node()
                .evaluation()
                .temporal_batches()
                .iter()
                .find(|batch| batch.placement() == demand.placement)
                .and_then(TimelineTemporalDemandBatch::title_image_domain)
                .ok_or_else(|| {
                    PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                        PreviewOutputStage::GeneratedSource,
                        "temporal title lost its original bound image domain",
                    ))
                })?;
            let request = preview_timeline_title_request(
                materialization,
                title,
                domain.producer_resolution(),
                color_context.working_color_space(),
            );
            let request_identity = request.identity();
            let raster = match (execution.title_frame)(request) {
                PreviewTimelineTitleFrame::Ready(raster) => raster,
                PreviewTimelineTitleFrame::Pending => {
                    return Err(PreviewTimelineAbort::Pending {
                        dependency: PreviewTimelinePendingDependency::BasicTitle(request_identity),
                    })
                }
                PreviewTimelineTitleFrame::Unavailable { reason } => {
                    return Err(PreviewTimelineAbort::Unavailable(reason))
                }
            };
            if !raster.matches_request(request_identity)
                || raster.diagnostics().face_fingerprint != domain.font_fingerprint()
            {
                return Err(PreviewTimelineAbort::Unavailable(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::GeneratedSource,
                        "temporal title reply changed the original request or font",
                    ),
                ));
            }
            let mut identity =
                PreviewSemanticIdentityBuilder::new(b"mondrian.preview.temporal-title.v1");
            raster.identity().digest().hash(&mut identity);
            demand.effect_request.hash(&mut identity);
            domain.image().origin().hash(&mut identity);
            let scratch = execution.scratch;
            let control = &mut *execution.control;
            let frame = domain.image().materialize::<PreviewTimelineAbort>(
                &raster,
                |bytes| {
                    scratch
                        .borrow()
                        .admit_cpu_active_working_set(
                            bytes as u64,
                            TimelineCpuCompositePrecision::Float32,
                        )
                        .map_err(|error| {
                            PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                                PreviewOutputStage::GeneratedSource,
                                error.to_string(),
                            ))
                        })
                },
                || {
                    control.check().map_err(|_| {
                        PreviewTimelineAbort::Unavailable(PreviewUnavailability::stopped(
                            PreviewOutputStage::GeneratedSource,
                            "temporal title materialization stopped",
                        ))
                    })
                },
            )?;
            let source_plane = Resolution {
                width: domain.image().extent().width(),
                height: domain.image().extent().height(),
            };
            let frame = MediaPreviewFrame::from_working(
                frame,
                source_plane,
                identity.finish_identity(),
                FramePresentationQuality::Ready,
                PreviewDecodeExecutionSummary::default(),
            )
            .with_source_to_display_affine(domain.image().sampled_source_to_author());
            preview_temporal_source_from_media_frame(
                execution,
                demand,
                frame,
                color_context.working_color_space(),
            )
            .map(PreviewTemporalSourceResolution::Ready)
        }
        TimelineTemporalSource::Media {
            asset_id,
            source_sample,
            color_space_override,
            alpha_interpretation,
            picture_overrides,
            auto_tone_map,
        } => {
            let request = preview_temporal_media_request(
                *asset_id,
                *source_sample,
                *color_space_override,
                *alpha_interpretation,
                *picture_overrides,
                *auto_tone_map,
                target_resolution,
                color_context,
                image_scale_requirement,
            );
            let frame = match (execution.media_frame)(request) {
                PreviewTimelineMediaFrame::Ready(frame) => frame,
                PreviewTimelineMediaFrame::Pending { .. } => {
                    return Ok(PreviewTemporalSourceResolution::Pending);
                }
                PreviewTimelineMediaFrame::Unavailable { reason } => {
                    return Err(PreviewTimelineAbort::Unavailable(
                        PreviewMediaSourceRole::Temporal {
                            clip_id: demand.placement.clip_id,
                            time: demand.effect_request.time(),
                        }
                        .failure(reason, *asset_id),
                    ));
                }
            };
            preview_temporal_source_from_media_frame(
                execution,
                demand,
                frame,
                color_context.working_color_space(),
            )
            .map(PreviewTemporalSourceResolution::Ready)
        }
        TimelineTemporalSource::NestedSequence { sequence_id, source_sample, .. } => {
            let child_id = prepared_nested_child(
                execution.closure,
                inputs.node().id(),
                demand.placement,
                PreparedVisualNestedSample::Temporal(demand.effect_request),
            )?;
            let child_node = prepared_visual_node(execution.closure, child_id)?;
            if child_node.sequence_id() != *sequence_id {
                return Err(PreviewTimelineAbort::Unavailable(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "temporal nested binding expected Sequence {sequence_id} but closure resolved {}",
                            child_node.sequence_id()
                        ),
                    ),
                ));
            }
            let expected = demand.effect_request.frame_extent();
            if child_node.execution_resolution().width != expected.width()
                || child_node.execution_resolution().height != expected.height()
            {
                return Err(PreviewTimelineAbort::Unavailable(
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "nested Sequence {sequence_id} temporal Preview extent {}x{} differs from admitted Effect extent {}x{}",
                            child_node.execution_resolution().width,
                            child_node.execution_resolution().height,
                            expected.width(),
                            expected.height()
                        ),
                    ),
                ));
            }
            let projection_is_valid = match source_sample.boundary() {
                mondrian_core::SourceSamplingBoundary::Covering => {
                    child_node.time() <= source_sample.time()
                }
                mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                    child_node.time() < source_sample.time()
                }
            };
            if !projection_is_valid {
                return Err(PreviewTimelineAbort::Unavailable(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "temporal nested closure projected Sequence {sequence_id} outside requested source sample {source_sample:?}"
                        ),
                    ),
                ));
            }
            let frame = prepared_preview_nested_output(
                inputs,
                demand.placement,
                PreparedVisualNestedSample::Temporal(demand.effect_request),
            )?
            .clone();
            preview_temporal_source_from_media_frame(
                execution,
                demand,
                frame,
                color_context.working_color_space(),
            )
            .map(PreviewTemporalSourceResolution::Ready)
        }
        TimelineTemporalSource::SolidColor { color } => {
            let extent = demand.effect_request.frame_extent();
            let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                sampling: materialization
                    .image_sampling(Resolution { width: extent.width(), height: extent.height() })
                    .map_err(|error| {
                        PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                            PreviewOutputStage::GeneratedSource,
                            error.to_string(),
                        ))
                    })?,
                width: extent.width(),
                height: extent.height(),
                data: vec![
                    [color.r, color.g, color.b, color.a];
                    extent.width() as usize * extent.height() as usize
                ],
                color_space: color_context.working_color_space(),
            });
            let mut identity =
                PreviewSemanticIdentityBuilder::new(b"mondrian.preview.temporal-solid.v1");
            demand.placement.hash(&mut identity);
            demand.effect_request.hash(&mut identity);
            for component in [color.r, color.g, color.b, color.a] {
                component.to_bits().hash(&mut identity);
            }
            Ok(PreviewTemporalSourceResolution::Ready(
                ResolvedPreviewTemporalSource {
                    tile: preview_temporal_tile(&frame, demand, execution.control)?,
                    logical_resolution: materialization.author_resolution(),
                    source_to_display_affine: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                    identity: identity.finish_identity(),
                    presentation_quality: FramePresentationQuality::Ready,
                    decode_execution: PreviewDecodeExecutionSummary::default(),
                    cross_call_reusable: true,
                },
            ))
        }
    }
}

fn preview_temporal_source_from_media_frame<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    demand: &TimelineTemporalSourceDemand,
    frame: MediaPreviewFrame,
    working_color_space: mondrian_core::WorkingColorSpace,
) -> Result<ResolvedPreviewTemporalSource, PreviewTimelineAbort> {
    let identity = frame.identity();
    let logical_resolution = frame.logical_resolution();
    let source_to_display_affine = frame.source_to_display_affine();
    let presentation_quality = frame.presentation_quality();
    let decode_execution = frame.decode_execution();
    let cross_call_reusable = frame.permits_cross_call_reuse();
    let working = {
        let mut scratch = execution.scratch.borrow_mut();
        frame
            .working_frame_with_session(scratch.color_execution_mut())
            .map_err(|error| {
                PreviewTimelineAbort::Unavailable(
                    PreviewCpuExecutionError::WorkingFrame(error).unavailability(),
                )
            })?
    };
    if let Some(diagnostics) = working.color_diagnostics {
        execution.facts.push(PreviewTimelineExecutionFact::ColorTransform(diagnostics));
    }
    execution.facts.push(PreviewTimelineExecutionFact::ColorStage(
        working.stage_diagnostics,
    ));
    let descriptor = working.frame.descriptor();
    let expected = demand.effect_request.frame_extent();
    if descriptor.width != expected.width()
        || descriptor.height != expected.height()
        || descriptor.color_space.working() != Some(working_color_space)
    {
        return Err(PreviewTimelineAbort::Unavailable(
            PreviewUnavailability::blocked(
                PreviewOutputStage::InputAdaptation,
                format!(
                    "Clip {} temporal source does not satisfy {}x{} straight-alpha working input",
                    demand.placement.clip_id,
                    expected.width(),
                    expected.height()
                ),
            ),
        ));
    }
    Ok(ResolvedPreviewTemporalSource {
        tile: preview_temporal_tile(&working.frame, demand, execution.control)?,
        logical_resolution,
        source_to_display_affine,
        identity,
        presentation_quality,
        decode_execution,
        cross_call_reusable,
    })
}

fn preview_temporal_tile(
    frame: &CpuColorFrame,
    demand: &TimelineTemporalSourceDemand,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectFrameTileF32, PreviewTimelineAbort> {
    use mondrian_effects::EffectTemporalFrameProviderError;

    let request = demand.effect_request;
    EffectFrameTileF32::from_working_frame(
        frame.rgba_f32(),
        request,
        request.time().numerator(),
        &mut || control.check().map_err(|_| EffectTemporalFrameProviderError::Canceled),
    )
    .map_err(|error| {
        let reason = if matches!(error, EffectTemporalFrameProviderError::Canceled) {
            PreviewUnavailability::stopped(
                PreviewOutputStage::InputAdaptation,
                "temporal source tile materialization was stopped",
            )
        } else {
            PreviewUnavailability::failed(
                PreviewOutputStage::InputAdaptation,
                format!("Preview temporal source tile is invalid: {error}"),
            )
        };
        PreviewTimelineAbort::Unavailable(reason)
    })
}

fn preview_child_canvas_policy(
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
) -> Result<PreparedVisualChildCanvasPolicy, PreviewUnavailability> {
    Ok(match raster_requirement {
        PreviewRasterRequirement::CanonicalProgram => PreparedVisualChildCanvasPolicy::Authored,
        PreviewRasterRequirement::Viewer => {
            PreparedVisualChildCanvasPolicy::preview_scaled(runtime_scale.dimension_divisor())
                .map_err(|error| {
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        error.to_string(),
                    )
                })?
        }
    })
}

fn prepare_preview_frame_closure_with_projection(
    graph: PreviewTimelineGraph<'_>,
    request: &PreviewTimelineFrameRequest<'_>,
    clip_input: Option<&PreparedClipEffectInputSample>,
    projection: Option<&auxiliary_projection::SourceProjection>,
    grain_binding: &mut Option<&mut PreviewGrainGraphBinder<'_>>,
) -> Result<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>, PreviewTimelineAbort> {
    graph
        .programs
        .borrow_mut()
        .bind_project_color_engine(request.color_context.engine());
    let child_canvas_policy = match request.raster_requirement {
        PreviewRasterRequirement::CanonicalProgram => PreparedVisualChildCanvasPolicy::Authored,
        PreviewRasterRequirement::Viewer => PreparedVisualChildCanvasPolicy::preview_scaled(
            request.runtime_scale.dimension_divisor(),
        )
        .map_err(|error| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                error.to_string(),
            )
        })?,
    };
    let mut grain_abort = None;
    let closure_request = PreparedVisualFrameClosureRequest {
        root_sequence: request.root_sequence,
        sequences: request.sequences,
        root_position: FramePosition::new(request.frame.max(0), request.root_sequence.time_base()),
        root_resolution: request.target_resolution,
        root_color_context: request.color_context.clone(),
        child_canvas_policy,
    };
    let bind_program = |sequence: &Sequence| {
        let binding = match projection {
            Some(projection) => projection.resolve(sequence, graph),
            None => graph.resolve_program(sequence).map_err(|error| error.to_string()),
        }?;
        if binding.program().color_engine() != request.color_context.engine() {
            return Err(format!(
                "Sequence {} visual program was prepared for a different color engine",
                sequence.id
            ));
        }
        Ok(binding)
    };
    let evaluate = |program: &Arc<mondrian_renderer::PreparedVisualProgram>,
                    invocation: PreparedVisualFrameInvocation<'_>| {
        let view = projection
            .map(|projection| projection.view(program, invocation.instance_path))
            .transpose()?;
        let evaluation = graph
            .evaluate(
                view.as_ref().unwrap_or(program),
                invocation,
                request.title_assets.clone(),
                grain_binding,
                &mut grain_abort,
            )
            .map_err(|error| error.to_string())?;
        match view {
            Some(view) => Ok(evaluation.with_auxiliary_preview_program(view)),
            None => Ok(evaluation),
        }
    };
    let closure = match clip_input {
        Some(input) => {
            prepare_bound_clip_effect_input_closure(closure_request, input, bind_program, evaluate)
        }
        None => {
            prepare_bound_visual_frame_closure_for_targets(closure_request, bind_program, evaluate)
        }
    };
    if let Some(abort) = grain_abort {
        return Err(abort);
    }
    let closure = closure.map_err(|error| {
        PreviewUnavailability::blocked(PreviewOutputStage::TimelineEvaluation, error.to_string())
    })?;
    reject_auxiliary_visual_cycles(&closure)?;
    let mut scratch = graph.scratch.borrow_mut();
    let closure = closure
        .try_map_payload(|node, closure| {
            // Temporal extraction rewrites the current Clip graph. Inspect the
            // retained original graph before any source demand can be materialized.
            for batch in node.evaluation().temporal_batches() {
                if batch.graph().image_scale_requirement()
                    == mondrian_effects::EffectImageScaleRequirement::Unit
                {
                    return Err(
                        TimelinePreviewEffectRouteError::UnitScaleTemporalUnsupported {
                            placement: batch.placement(),
                        },
                    );
                }
            }
            let node_resolution = node.execution_resolution();
            PreparedTimelinePreviewEffectRoutes::prepare(
                node.evaluation().plan(),
                EffectFrameExtent::new(node_resolution.width, node_resolution.height),
                graph.heterogeneous_graph_budget,
                &mut scratch,
                |placement| {
                    let child =
                        node.nested_child(placement, PreparedVisualNestedSample::Current)?;
                    let child_resolution = closure.node(child)?.execution_resolution();
                    Some(EffectFrameExtent::new(
                        child_resolution.width,
                        child_resolution.height,
                    ))
                },
            )
            .and_then(|routes| {
                routes.bind_clip_processor_inputs(
                    node.program(),
                    node.evaluation().execution_request(),
                )
            })
        })
        .map_err(|error| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                error.to_string(),
            )
        })?;
    drop(scratch);
    let root = closure.root();
    for node in closure.nodes() {
        let admission = if node.id() == root && node.clip_effect_input().is_none() {
            node.evaluation().payload().admit_root()
        } else {
            node.evaluation().payload().admit_nested_materialization()
        };
        admission.map_err(|error| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "Sequence {} frame {} Effect route admission failed: {error}",
                    node.sequence_id(),
                    node.frame()
                ),
            )
        })?;
    }
    Ok(closure)
}

#[allow(clippy::type_complexity)]
fn prepare_preview_frame_closure_with_admission(
    graph: PreviewTimelineGraph<'_>,
    root_sequence: &Sequence,
    sequences: &[Sequence],
    frame: i64,
    root_resolution: Resolution,
    root_color_context: ProgramColorContext,
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    allow_interactive_approximation: bool,
    allow_ordered: bool,
    clip_input: Option<&PreparedClipEffectInputSample>,
    grain_binding: &mut Option<&mut PreviewGrainGraphBinder<'_>>,
) -> Result<
    (
        PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
        bool,
    ),
    PreviewTimelineAbort,
> {
    let child_canvas_policy = preview_child_canvas_policy(runtime_scale, raster_requirement)
        .map_err(PreviewTimelineAbort::Unavailable)?;
    let mut grain_abort = None;
    let closure_request = PreparedVisualFrameClosureRequest {
        root_sequence,
        sequences,
        root_position: FramePosition::new(frame, root_sequence.time_base()),
        root_resolution,
        root_color_context,
        child_canvas_policy,
    };
    let bind_program =
        |sequence: &Sequence| graph.resolve_program(sequence).map_err(|error| error.to_string());
    let evaluate = |program: &Arc<mondrian_renderer::PreparedVisualProgram>,
                    invocation: PreparedVisualFrameInvocation<'_>| {
        graph
            .evaluate(program, invocation, None, grain_binding, &mut grain_abort)
            .map_err(|error| error.to_string())
    };
    let closure = match clip_input {
        Some(input) => {
            prepare_bound_clip_effect_input_closure(closure_request, input, bind_program, evaluate)
        }
        None => {
            prepare_bound_visual_frame_closure_for_targets(closure_request, bind_program, evaluate)
        }
    };
    if let Some(abort) = grain_abort {
        return Err(abort);
    }
    let closure = closure.map_err(|error| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
            PreviewOutputStage::TimelineEvaluation,
            error.to_string(),
        ))
    })?;
    reject_auxiliary_visual_cycles(&closure)?;
    let requires_continuity =
        closure.nodes().iter().filter(|node| node.is_current_sample()).any(|node| {
            mondrian_renderer::timeline_plan_requires_continuity(node.evaluation().plan())
        });
    // The ordered range worker currently owns only pixel and title demand
    // resolution. Auxiliary Sequence/Clean Plate/Input History/asset sources
    // are prepared by the ordinary closure path, which also executes
    // continuity graphs through their frozen temporal batches. Keep those
    // graphs on the capability-complete path instead of admitting a range
    // preflight that cannot supply their inputs.
    let needs_ordered =
        allow_ordered && requires_continuity && !preview_closure_requires_auxiliary_path(&closure);
    let mut scratch = graph.scratch.borrow_mut();
    let closure = closure
        .try_map_payload(|node, closure| {
            if needs_ordered {
                return Ok(PreparedTimelinePreviewEffectRoutes::default());
            }
            // Temporal extraction rewrites the current Clip graph. Inspect the
            // retained original graph before any source demand can be materialized.
            for batch in node.evaluation().temporal_batches() {
                if batch.graph().image_scale_requirement()
                    == mondrian_effects::EffectImageScaleRequirement::Unit
                {
                    return Err(
                        TimelinePreviewEffectRouteError::UnitScaleTemporalUnsupported {
                            placement: batch.placement(),
                        },
                    );
                }
            }
            let node_resolution = node.execution_resolution();
            let prepare_routes = if allow_interactive_approximation && node.is_current_sample() {
                PreparedTimelinePreviewEffectRoutes::prepare_interactive
            } else {
                PreparedTimelinePreviewEffectRoutes::prepare
            };
            prepare_routes(
                node.evaluation().plan(),
                EffectFrameExtent::new(node_resolution.width, node_resolution.height),
                graph.heterogeneous_graph_budget,
                &mut scratch,
                |placement| {
                    let child =
                        node.nested_child(placement, PreparedVisualNestedSample::Current)?;
                    let child_resolution = closure.node(child)?.execution_resolution();
                    Some(EffectFrameExtent::new(
                        child_resolution.width,
                        child_resolution.height,
                    ))
                },
            )
            .and_then(|routes| {
                routes.bind_clip_processor_inputs(
                    node.program(),
                    node.evaluation().execution_request(),
                )
            })
        })
        .map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                error.to_string(),
            ))
        })?;
    drop(scratch);
    let root = closure.root();
    // The ordered worker must establish range coverage before admitting its
    // CPU routes. A single arbitrary sample cannot establish that coverage.
    if needs_ordered {
        return Ok((closure, true));
    }
    for node in closure.nodes() {
        let admission = if node.id() == root && node.clip_effect_input().is_none() {
            node.evaluation().payload().admit_root()
        } else {
            node.evaluation().payload().admit_nested_materialization()
        };
        admission.map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "Sequence {} frame {} Effect route admission failed: {error}",
                    node.sequence_id(),
                    node.frame()
                ),
            ))
        })?;
    }
    Ok((closure, false))
}

/// Translate any recorder-proven auxiliary Sequence cycle into the stable
/// preview error contract shared by projection and admission closure views.
fn reject_auxiliary_visual_cycles<T>(
    closure: &PreparedVisualFrameClosure<T>,
) -> Result<(), PreviewTimelineAbort> {
    for node in closure.nodes() {
        for (_, source) in node.auxiliary_visual_sources() {
            if let PreparedAuxiliaryVisualSource::Unavailable(
                mondrian_renderer::PreparedAuxiliaryVisualUnavailable::Cycle(path),
            ) = source
            {
                return Err(PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    mondrian_renderer::PreparedVisualFrameClosureError::Cycle {
                        path: path.clone(),
                    }
                    .to_string(),
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Whether a prepared closure owns any auxiliary source that must be resolved
/// by the ordinary Preview source pipeline. Grain sample slots are excluded:
/// they are bound directly by the media grain calibration path and are already
/// supported by ordered continuity execution.
fn preview_closure_requires_auxiliary_path<T>(closure: &PreparedVisualFrameClosure<T>) -> bool {
    closure.nodes().iter().any(|node| {
        if !node.auxiliary_visual_sources().is_empty() {
            return true;
        }
        node.evaluation().plan().elements.iter().any(|element| {
            let mut required = false;
            let _ = element.visit_effect_graphs(|placement, graph| {
                required |= graph.auxiliary_inputs().iter().any(|spec| {
                    PreparedVisualAuxiliaryKey::for_slot(graph, placement, spec.slot()).is_some_and(
                        |key| {
                            matches!(
                                key.address,
                                PreparedVisualAuxiliaryAddress::Authored(_)
                                    | PreparedVisualAuxiliaryAddress::CleanPlate
                                    | PreparedVisualAuxiliaryAddress::InputHistory(_)
                            )
                        },
                    )
                });
                Ok::<(), std::convert::Infallible>(())
            });
            required
        })
    })
}

#[derive(Clone)]
enum PreparedPreviewSourceDemand {
    Media {
        request: PreviewTimelineMediaRequest,
        role: PreviewMediaSourceRole,
        root_composite_input: bool,
    },
    BasicTitle(PreviewTimelineTitleRequest),
    Auxiliary(PreviewAuxiliaryAssetRequest),
}

#[derive(Clone, Copy)]
enum PreviewMediaSourceRole {
    Current,
    Transition,
    Auxiliary,
    Temporal {
        clip_id: mondrian_core::ClipId,
        time: mondrian_core::TimelineTime,
    },
}

impl PreviewMediaSourceRole {
    fn failure(self, reason: PreviewUnavailability, asset_id: AssetId) -> PreviewUnavailability {
        match self {
            Self::Current => reason.with_context(format_args!("media {asset_id}")),
            Self::Transition => reason.with_context(format_args!("Transition media {asset_id}")),
            Self::Auxiliary => reason.with_context(format_args!("auxiliary media {asset_id}")),
            Self::Temporal { clip_id, time } => reason.with_context(format_args!(
                "temporal media source for Clip {clip_id} at {time}"
            )),
        }
    }
}

/// One original attempt retained by the evaluation working set. Sources may
/// resume producer waits before DSP; Executing only polls the same owned work
/// and never replays a partially executed graph.
pub(crate) struct PreviewTimelinePreparation {
    source_definitions:
        Option<Arc<super::preview_processor_sources::PreviewProcessorSourceDefinitions>>,
    closure: Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
    original_closure: Arc<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
    frozen_programs: HashMap<SequenceId, Arc<mondrian_renderer::PreparedVisualProgram>>,
    unavailable_auxiliary: Vec<mondrian_core::VisualSourceReference>,
    unavailable_visual: auxiliary_projection::UnavailableVisualSources,
    projection_context: Option<Arc<auxiliary_projection::PreviewAuxiliaryProjectionContext>>,
    demands: Vec<PreparedPreviewSourceDemand>,
    state: PreviewPreparationState,
    author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
    graph_budget: EffectGraphExecutionBudget,
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    allow_interactive_approximation: bool,
    allow_ordered: bool,
    ordered: Option<ordered::OrderedPreview>,
}

/// Only the evaluation owns this interest. Worker/result payloads hold Weak,
/// so neither a queued payload nor its Broker handle forms an ownership cycle.
#[derive(Debug)]
pub(crate) struct PreviewTimelineWorkInterest {
    cancellation:
        std::sync::OnceLock<super::preview_visual_execution_task::VisualExecutionCancellation>,
}
impl Drop for PreviewTimelineWorkInterest {
    fn drop(&mut self) {
        if let Some(cancellation) = self.cancellation.get() {
            cancellation.cancel();
        }
    }
}
struct PreviewTimelineWorkOwner {
    work: Arc<PreparedPreviewTimelineWork>,
    _interest: Arc<PreviewTimelineWorkInterest>,
}

enum PreviewPreparationState {
    Sources(PreviewSourcePreparation),
    Executing(PreviewTimelineWorkOwner),
}

impl PreviewTimelinePreparation {
    pub(crate) fn requires_auxiliary_source_revalidation(&self) -> bool {
        matches!(self.state, PreviewPreparationState::Sources(_))
            && self
                .demands
                .iter()
                .any(|demand| matches!(demand, PreparedPreviewSourceDemand::Auxiliary(_)))
    }

    pub(crate) fn executing_ordered_render(&self) -> bool {
        matches!(&self.state, PreviewPreparationState::Executing(owner) if owner.work.ordered.is_some())
    }

    pub(crate) fn retained_title_bytes(&self) -> Option<u64> {
        match &self.state {
            PreviewPreparationState::Sources(sources) => sources.title_bytes(),
            PreviewPreparationState::Executing(owner) => owner.work.sources.title_bytes(),
        }
    }
    pub(crate) fn request(&self) -> &TimelineFrameExecutionRequest {
        self.closure
            .node(self.closure.root())
            .expect("prepared closure root")
            .evaluation()
            .execution_request()
    }

    pub(crate) fn compatible_scope(
        &self,
        generation: u64,
        author_snapshot: Option<PreparedVisualAuthorSnapshotIdentity>,
        budget: EffectGraphExecutionBudget,
    ) -> bool {
        self.request().generation() == generation
            && !self.request().cancellation().is_canceled()
            && self.author_snapshot == author_snapshot
            && self.graph_budget == budget
    }

    fn matches(
        &self,
        request: &PreviewTimelineFrameRequest<'_>,
        graph: PreviewTimelineGraph<'_>,
    ) -> bool {
        let root = self.closure.node(self.closure.root()).expect("prepared closure root");
        if !self.compatible_scope(
            graph.generation,
            graph.author_snapshot,
            graph.heterogeneous_graph_budget,
        ) || root.sequence_id() != request.root_sequence.id
            || root.sequence_revision() != request.root_sequence.revision
            || root.position()
                != FramePosition::new(request.frame.max(0), request.root_sequence.time_base())
            || root.execution_resolution() != request.target_resolution
            || root.color_context() != &request.color_context
            || self.runtime_scale != request.runtime_scale
            || self.raster_requirement != request.raster_requirement
            || self.allow_interactive_approximation != request.allow_interactive_approximation
            || self.allow_ordered != request.allow_ordered
        {
            return false;
        }
        // Production has a trusted immutable author snapshot. Validation callers
        // without it must still detect in-place edits to any frozen child.
        graph.author_snapshot.is_some()
            || self.closure.nodes().iter().all(|node| {
                let sequence = if node.sequence_id() == request.root_sequence.id {
                    Some(request.root_sequence)
                } else {
                    request.sequences.iter().find(|sequence| sequence.id == node.sequence_id())
                };
                sequence.is_some_and(|sequence| {
                    graph.resolve_program(sequence).is_ok_and(|binding| {
                        binding.program().visual_author_fingerprint()
                            == node.program().visual_author_fingerprint()
                            && binding.program().effect_registry_revision()
                                == node.program().effect_registry_revision()
                    })
                })
            })
    }
}

/// Exact input results within this attempt; the original producers remain the
/// cache authority. Full Ready values survive retries and retain their leases.
#[derive(Clone, Default)]
struct PreviewSourcePreparation {
    media: HashMap<PreviewTimelineMediaRequest, PreviewTimelineMediaFrame>,
    cpu_root_media: HashSet<PreviewTimelineMediaRequest>,
    titles: HashMap<BasicTitleRasterRequestIdentity, PreviewTimelineTitleFrame>,
    auxiliary: HashMap<PreviewAuxiliaryAssetRequest, PreviewAuxiliaryAssetPlan>,
    unavailable_auxiliary: HashSet<PreviewAuxiliaryAssetRequest>,
}

impl PreviewSourcePreparation {
    fn title_bytes(&self) -> Option<u64> {
        self.titles.values().try_fold(0_u64, |total, value| match value {
            PreviewTimelineTitleFrame::Ready(frame) => {
                total.checked_add(u64::try_from(frame.retained_bytes()).ok()?)
            }
            _ => Some(total),
        })
    }
}

fn refresh_prepared_auxiliary_sources(
    sources: &mut PreviewSourcePreparation,
    demands: &[PreparedPreviewSourceDemand],
    auxiliary_asset: &mut Option<&mut PreviewAuxiliaryAssetResolver<'_>>,
    allow_missing: bool,
    queried_auxiliary: &mut HashSet<PreviewAuxiliaryAssetRequest>,
) -> Result<(), PreviewTimelineAbort> {
    let PreviewSourcePreparation { media, auxiliary, unavailable_auxiliary, .. } = sources;
    // Refresh facts on every pre-DSP retry. A Ready raster may be retained only
    // while its ordinary source key still matches the current Asset authority.
    for demand in demands {
        let PreparedPreviewSourceDemand::Auxiliary(request) = demand else {
            continue;
        };
        if !queried_auxiliary.insert(request.clone()) {
            continue;
        }
        let planned = match auxiliary_asset.as_deref_mut() {
            Some(resolve) => resolve(request),
            None => Err(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "auxiliary Asset facts resolver is unavailable",
            )
            .into()),
        };
        match planned {
            Ok(plan) => {
                unavailable_auxiliary.remove(request);
                if let Some(previous) = auxiliary.insert(request.clone(), plan.clone())
                    && previous != plan
                    && let Some(old_media) = previous.media_request
                {
                    media.remove(&old_media);
                }
            }
            Err(reason) => {
                if let Some(previous) = auxiliary.remove(request)
                    && let Some(old_media) = previous.media_request
                {
                    media.remove(&old_media);
                }
                if allow_missing && reason.permits_missing_source_fallback() {
                    unavailable_auxiliary.insert(request.clone());
                } else {
                    return Err(PreviewTimelineAbort::Unavailable(reason.into()));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn admit_prepared_preview_sources(
    sources: &mut PreviewSourcePreparation,
    demands: &[PreparedPreviewSourceDemand],
    media_frame: &mut impl FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    title_frame: &mut impl FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
    mut auxiliary_asset: Option<&mut PreviewAuxiliaryAssetResolver<'_>>,
) -> Result<(), PreviewTimelineAbort> {
    let mut queried_auxiliary = HashSet::new();
    refresh_prepared_auxiliary_sources(
        sources,
        demands,
        &mut auxiliary_asset,
        false,
        &mut queried_auxiliary,
    )?;
    admit_prepared_preview_source_pixels(sources, demands, media_frame, title_frame)?;
    if sources.rebind_mixed_root_media(demands) {
        admit_prepared_preview_source_pixels(sources, demands, media_frame, title_frame)?;
    }
    Ok(())
}

impl PreviewSourcePreparation {
    /// A root stack with finite extended alpha and another GPU-only image
    /// requires CPU composition. Choose CPU-addressable producers for those
    /// dependency slots before dispatching any Timeline processing.
    #[cfg(test)]
    fn rebind_mixed_root_media(&mut self, demands: &[PreparedPreviewSourceDemand]) -> bool {
        let root_media = demands.iter().filter_map(|demand| match demand {
            PreparedPreviewSourceDemand::Media { request, root_composite_input: true, .. } => {
                Some(request)
            }
            _ => None,
        });
        let has_extended_alpha = root_media.clone().any(|request| {
            matches!(self.media.get(request), Some(PreviewTimelineMediaFrame::Ready(frame))
                if frame.requires_exact_alpha_composition())
        });
        if !has_extended_alpha {
            return false;
        }

        let mut rebound = false;
        for request in root_media {
            if !request.cpu_working_required
                && matches!(self.media.get(request), Some(PreviewTimelineMediaFrame::Ready(frame))
                    if frame.requires_gpu_for_working_pixels())
                && self.cpu_root_media.insert(request.clone())
            {
                self.media.remove(request);
                rebound = true;
            }
        }
        rebound
    }
}

fn admit_prepared_preview_source_pixels(
    sources: &mut PreviewSourcePreparation,
    demands: &[PreparedPreviewSourceDemand],
    media_frame: &mut impl FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    title_frame: &mut impl FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
) -> Result<(), PreviewTimelineAbort> {
    let PreviewSourcePreparation { media, cpu_root_media, titles, auxiliary, .. } = sources;
    let mut pending = None;
    let mut retry_admission = None;
    let mut unavailable = None;
    let mut auxiliary_demands = Vec::new();
    let mut active_auxiliary = HashSet::new();
    let mut retained_media = HashSet::new();
    let mut retained_titles = HashSet::new();
    for demand in demands {
        match demand {
            PreparedPreviewSourceDemand::Auxiliary(request) => {
                active_auxiliary.insert(request);
                let Some(plan) = auxiliary.get(request) else {
                    return Err(PreviewTimelineAbort::Unavailable(
                        PreviewUnavailability::failed(
                            PreviewOutputStage::MediaResolution,
                            "active auxiliary input has no source-admission proof",
                        ),
                    ));
                };
                if let Some(request) = &plan.media_request {
                    retained_media.insert(request.clone());
                    auxiliary_demands.push(PreparedPreviewSourceDemand::Media {
                        request: request.clone(),
                        role: PreviewMediaSourceRole::Auxiliary,
                        root_composite_input: false,
                    });
                }
            }
            PreparedPreviewSourceDemand::Media { request, .. } => {
                retained_media.insert(request.clone());
            }
            PreparedPreviewSourceDemand::BasicTitle(request) => {
                retained_titles.insert(request.identity());
            }
        }
    }
    media.retain(|request, _| retained_media.contains(request));
    titles.retain(|request, _| retained_titles.contains(request));
    let mut temporal_pending = 0usize;
    let mut queried_media = HashSet::new();
    let mut queried_titles = HashSet::new();
    // Admit the whole source batch even if an earlier result waits or fails.
    // This lets the original media/raster producers make progress together.
    for demand in demands.iter().chain(&auxiliary_demands) {
        match demand {
            PreparedPreviewSourceDemand::Media { request, role, .. } => {
                let role = *role;
                let asset_id = request.asset_id;
                let first_query = queried_media.insert(request);
                let carrier_request = || PreviewTimelineMediaRequest {
                    cpu_working_required: request.cpu_working_required
                        || cpu_root_media.contains(request),
                    ..request.clone()
                };
                let response = match media.entry(request.clone()) {
                    Entry::Occupied(mut entry) => {
                        if first_query
                            && !matches!(entry.get(), PreviewTimelineMediaFrame::Ready(frame)
                            if frame.presentation_quality() == FramePresentationQuality::Ready)
                        {
                            entry.insert(media_frame(carrier_request()));
                        }
                        entry.into_mut()
                    }
                    Entry::Vacant(entry) => entry.insert(media_frame(carrier_request())),
                };
                match response {
                    PreviewTimelineMediaFrame::Ready(_) => {}
                    PreviewTimelineMediaFrame::Pending { wait } => {
                        let dependency = match role {
                            PreviewMediaSourceRole::Temporal { clip_id, .. } => {
                                temporal_pending = temporal_pending.saturating_add(1);
                                PreviewTimelinePendingDependency::Temporal {
                                    clip_id,
                                    pending_sources: 0,
                                }
                            }
                            PreviewMediaSourceRole::Current
                            | PreviewMediaSourceRole::Transition
                            | PreviewMediaSourceRole::Auxiliary => {
                                PreviewTimelinePendingDependency::Media { asset_id, wait: *wait }
                            }
                        };
                        pending.get_or_insert(dependency);
                        if *wait == PreviewTimelineMediaWait::RetryAdmission {
                            // A temporal request without a producer must also retry;
                            // waiting for producer publication would suppress admission.
                            retry_admission.get_or_insert(
                                PreviewTimelinePendingDependency::Media { asset_id, wait: *wait },
                            );
                        }
                    }
                    PreviewTimelineMediaFrame::Unavailable { reason } => {
                        unavailable.get_or_insert_with(|| role.failure(reason.clone(), asset_id));
                    }
                }
            }
            PreparedPreviewSourceDemand::BasicTitle(request) => {
                let identity = request.identity();
                let first_query = queried_titles.insert(identity);
                let response = match titles.entry(identity) {
                    Entry::Occupied(mut entry) => {
                        if first_query
                            && !matches!(entry.get(), PreviewTimelineTitleFrame::Ready(_))
                        {
                            entry.insert(title_frame(request.clone()));
                        }
                        entry.into_mut()
                    }
                    Entry::Vacant(entry) => entry.insert(title_frame(request.clone())),
                };
                match response {
                    PreviewTimelineTitleFrame::Ready(_) => {}
                    PreviewTimelineTitleFrame::Pending => {
                        pending
                            .get_or_insert(PreviewTimelinePendingDependency::BasicTitle(identity));
                    }
                    PreviewTimelineTitleFrame::Unavailable { reason } => {
                        unavailable.get_or_insert_with(|| {
                            reason
                                .clone()
                                .with_context(format_args!("Basic Title raster request {identity}"))
                        });
                    }
                }
            }
            PreparedPreviewSourceDemand::Auxiliary(_) => {}
        }
    }
    for request in active_auxiliary {
        let plan = &auxiliary[request];
        let Some(request) = &plan.media_request else {
            continue;
        };
        let Some(PreviewTimelineMediaFrame::Ready(frame)) = media.get(request) else {
            continue;
        };
        if frame.presentation_quality() != FramePresentationQuality::Ready {
            pending.get_or_insert(PreviewTimelinePendingDependency::Media {
                asset_id: request.asset_id,
                wait: PreviewTimelineMediaWait::Producer,
            });
        } else if frame.source_key().is_none() {
            unavailable.get_or_insert_with(|| {
                PreviewUnavailability::failed(
                    PreviewOutputStage::InputAdaptation,
                    "auxiliary Ready media has no original source key",
                )
            });
        } else if frame.source_key() != Some(&plan.validated_key) {
            // Revision/device/color facts changed between planning and source
            // acquisition. Refresh this same pre-DSP attempt, never use the
            // new pixels with the old boundary/identity proof.
            media.remove(request);
            retry_admission.get_or_insert(PreviewTimelinePendingDependency::Media {
                asset_id: request.asset_id,
                wait: PreviewTimelineMediaWait::RetryAdmission,
            });
        }
    }
    if let Some(reason) = unavailable {
        return Err(PreviewTimelineAbort::Unavailable(reason));
    }
    if let Some(mut dependency) = retry_admission.or(pending) {
        if let PreviewTimelinePendingDependency::Temporal { pending_sources, .. } = &mut dependency
        {
            *pending_sources = temporal_pending;
        }
        return Err(PreviewTimelineAbort::Pending { dependency });
    }
    Ok(())
}

fn collect_prepared_visual_source_demands(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
) -> Result<Vec<PreparedPreviewSourceDemand>, PreviewUnavailability> {
    let mut demands = Vec::new();
    for node in closure.nodes() {
        let color_context = node.color_context();
        let target_resolution = node.execution_resolution();
        let temporal_placements = node
            .evaluation()
            .temporal_batches()
            .iter()
            .map(TimelineTemporalDemandBatch::placement)
            .chain(
                node.evaluation()
                    .temporal_media_inputs()
                    .iter()
                    .map(|input| input.media().placement),
            )
            .chain(
                node.evaluation()
                    .temporal_title_inputs()
                    .iter()
                    .map(|input| input.title().placement),
            )
            .collect::<HashSet<_>>();
        // Time discovery is image-domain independent. Admit the complete
        // original source wave now, including signed history and lookahead.
        for input in node.evaluation().temporal_media_inputs() {
            for (time, source) in input.source_samples() {
                let TimelineTemporalSource::Media {
                    asset_id,
                    source_sample,
                    color_space_override,
                    alpha_interpretation,
                    picture_overrides,
                    auto_tone_map,
                } = source
                else {
                    continue;
                };
                demands.push(PreparedPreviewSourceDemand::Media {
                    request: preview_temporal_media_request(
                        *asset_id,
                        *source_sample,
                        *color_space_override,
                        *alpha_interpretation,
                        *picture_overrides,
                        *auto_tone_map,
                        target_resolution,
                        color_context,
                        input.media().effect_graph.image_scale_requirement(),
                    ),
                    root_composite_input: false,
                    role: PreviewMediaSourceRole::Temporal {
                        clip_id: input.media().placement.clip_id,
                        time,
                    },
                });
            }
        }
        for input in node.evaluation().temporal_title_inputs() {
            for (_, title) in input.source_samples() {
                demands.push(PreparedPreviewSourceDemand::BasicTitle(
                    preview_timeline_title_request(
                        input.materialization_contract(),
                        title,
                        input.producer_resolution(),
                        color_context.working_color_space(),
                    ),
                ));
            }
        }
        for element in &node.evaluation().plan().elements {
            match element {
                TimelineRenderPlanElement::Media(media) => {
                    if !temporal_placements.contains(&media.placement) {
                        demands.push(PreparedPreviewSourceDemand::Media {
                            request: preview_timeline_media_request(media, node, closure.root())
                                .map_err(preview_route_unavailability)?,
                            role: PreviewMediaSourceRole::Current,
                            root_composite_input: node.id() == closure.root()
                                && media.opacity > 0.0,
                        });
                    }
                }
                TimelineRenderPlanElement::NestedSequence(_)
                | TimelineRenderPlanElement::RegisteredTransition(_) => {}
                TimelineRenderPlanElement::BasicTitle(title) => {
                    if temporal_placements.contains(&title.placement) {
                        continue;
                    }
                    demands.push(PreparedPreviewSourceDemand::BasicTitle(
                        preview_timeline_title_request(
                            node.materialization_contract(),
                            &title.title,
                            target_resolution,
                            color_context.working_color_space(),
                        ),
                    ));
                }
                TimelineRenderPlanElement::SolidColor(_)
                | TimelineRenderPlanElement::Adjustment(_)
                | TimelineRenderPlanElement::TimelineGrade(_) => {}
                TimelineRenderPlanElement::CrossDissolve(transition) => {
                    collect_prepared_transition_input_source_demand(
                        &transition.left,
                        node,
                        closure.root(),
                        transition.progress < 1.0,
                        &temporal_placements,
                        &mut demands,
                    )?;
                    collect_prepared_transition_input_source_demand(
                        &transition.right,
                        node,
                        closure.root(),
                        transition.progress > 0.0,
                        &temporal_placements,
                        &mut demands,
                    )?;
                }
            }
        }
    }
    collect_prepared_auxiliary_source_demands(closure, &mut demands)?;
    Ok(demands)
}

fn collect_prepared_auxiliary_source_demands(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    demands: &mut Vec<PreparedPreviewSourceDemand>,
) -> Result<(), PreviewUnavailability> {
    let mut seen = HashSet::new();
    for node in closure.nodes() {
        node.evaluation().visit_temporal_auxiliary_demands(
            |key, _, _| {
                if let Some(request) = fixed_grain_preview_request(node, key)? {
                    demands.push(PreparedPreviewSourceDemand::Media {
                        request,
                        role: PreviewMediaSourceRole::Auxiliary,
                        root_composite_input: false,
                    });
                } else if let Some(request) = temporal_preview_asset_request(node, key)? {
                    if seen.insert(request.clone()) {
                        demands.push(PreparedPreviewSourceDemand::Auxiliary(request));
                    }
                }
                Ok(())
            },
            |demand| {
                PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    format!(
                        "temporal auxiliary slot {} at {:?} has no frozen source",
                        demand.slot(),
                        demand.context_time()
                    ),
                )
            },
        )?;
        for element in &node.evaluation().plan().elements {
            element.visit_effect_graphs(
                |placement, graph| -> Result<(), PreviewUnavailability> {
                    for spec in graph.auxiliary_inputs() {
                        let key =
                            PreparedVisualAuxiliaryKey::for_slot(graph, placement, spec.slot())
                                .ok_or_else(|| {
                                    PreviewUnavailability::blocked(
                                        PreviewOutputStage::TimelineEvaluation,
                                        format!(
                                            "auxiliary slot {} has no frozen source",
                                            spec.slot()
                                        ),
                                    )
                                })?;
                        let PreparedVisualAuxiliaryAddress::Authored(
                            reference @ VisualSourceReference::Asset { .. },
                        ) = key.address
                        else {
                            continue;
                        };
                        let request = PreviewAuxiliaryAssetRequest {
                            reference,
                            sequence_time: node.time(),
                            target_resolution: node.execution_resolution(),
                            input_color: node.color_context().media_input(false),
                        };
                        if seen.insert(request.clone()) {
                            demands.push(PreparedPreviewSourceDemand::Auxiliary(request));
                        }
                    }
                    Ok(())
                },
            )?;
        }
    }
    Ok(())
}

fn fixed_grain_preview_request(
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    key: PreparedVisualAuxiliaryKey,
) -> Result<Option<PreviewTimelineMediaRequest>, PreviewUnavailability> {
    let PreparedVisualAuxiliaryAddress::GrainSample(picture) = key.address else {
        return Ok(None);
    };
    let media = key
        .placement
        .and_then(|placement| node.evaluation().plan().media_for_placement(placement))
        .ok_or_else(|| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                "fixed grain picture lost its owning media placement",
            )
        })?;
    Ok(Some(preview_temporal_media_request(
        media.asset_id,
        picture.target,
        media.color_space_override,
        media.alpha_interpretation,
        mondrian_core::PictureInterpretationOverrides {
            pixel_aspect_ratio: media.pixel_aspect_ratio_override,
            field_order: media.field_order_override,
        },
        media.auto_tone_map,
        Resolution {
            width: picture.extent.width(),
            height: picture.extent.height(),
        },
        node.color_context(),
        mondrian_effects::EffectImageScaleRequirement::Unit,
    )))
}

fn ready_fixed_grain_picture<'a>(
    sources: &'a PreviewSourcePreparation,
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    key: PreparedVisualAuxiliaryKey,
) -> Result<Option<&'a MediaPreviewFrame>, PreviewUnavailability> {
    let PreparedVisualAuxiliaryAddress::GrainSample(picture) = key.address else {
        return Ok(None);
    };
    let request = fixed_grain_preview_request(node, key)?.expect("validated grain sample key");
    let frame = match sources.media.get(&request) {
        Some(PreviewTimelineMediaFrame::Ready(frame))
            if frame.presentation_quality() == FramePresentationQuality::Ready
                && frame.cpu_image_domain() == Some((picture.extent, picture.sampling))
                && frame.source_key().is_some_and(|key| {
                    key.asset_id == request.asset_id
                        && key.source_sample() == picture.target
                        && key.decode.source().fingerprint() == picture.fingerprint
                        && key.decode.source().video_stream_index() == picture.video_stream_index
                }) =>
        {
            frame
        }
        _ => {
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::InputAdaptation,
                format!(
                    "fixed grain slot {} has no exact admitted sample picture",
                    key.slot
                ),
            ))
        }
    };
    Ok(Some(frame))
}

fn temporal_preview_asset_request(
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    key: PreparedVisualAuxiliaryKey,
) -> Result<Option<PreviewAuxiliaryAssetRequest>, PreviewUnavailability> {
    let PreparedVisualAuxiliaryAddress::Authored(reference @ VisualSourceReference::Asset { .. }) =
        key.address
    else {
        return Ok(None);
    };
    let placement = key.placement.expect("temporal auxiliary has a Clip placement");
    let sequence_time = node
        .program()
        .schedule()
        .clip_to_sequence_time(placement, placement.clip_time)
        .map_err(|error| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                error.to_string(),
            )
        })?;
    Ok(Some(PreviewAuxiliaryAssetRequest {
        reference,
        sequence_time,
        target_resolution: node.execution_resolution(),
        input_color: node.color_context().media_input(false),
    }))
}

fn standalone_preview_heterogeneous_graph_budget() -> EffectGraphExecutionBudget {
    EffectGraphExecutionBudget::new(
        64 * 1024 * 1024,
        64 * 1024 * 1024,
        64 * 1024 * 1024,
        64,
        192,
    )
}

fn project_preview_solid_transform(
    transform: [f32; 6],
    author_resolution: Resolution,
    target_resolution: Resolution,
) -> Result<[f32; 6], PreviewTimelineAbort> {
    project_affine_to_sampled_extents(
        transform,
        author_resolution,
        target_resolution,
        author_resolution,
        target_resolution,
    )
    .ok_or_else(|| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
            PreviewOutputStage::TimelineEvaluation,
            "Solid Color has invalid Preview transform geometry",
        ))
    })
}

fn resolve_prepared_visual_node<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
    plates: &clean_plate::ResolvedPlates,
) -> Result<Option<Vec<ResolvedPreviewElement>>, PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    let node_id = inputs.node().id();
    let (materialization, target_resolution, color_context, elements, temporal_batches, routes) = {
        let node = prepared_visual_node(execution.closure, node_id)?;
        (
            node.materialization_contract(),
            node.execution_resolution(),
            node.color_context().clone(),
            node.evaluation().plan().elements.clone(),
            node.evaluation().temporal_batches().to_vec(),
            node.evaluation().payload().clone(),
        )
    };
    let author_resolution = materialization.author_resolution();
    if elements.is_empty() {
        return Ok(None);
    }
    let temporal_layers =
        resolve_preview_temporal_batches(execution, inputs, &temporal_batches, plates)?;

    let mut resolved = Vec::with_capacity(elements.len());
    for element in elements {
        let mut owners = Vec::new();
        let _: Result<(), std::convert::Infallible> =
            element.visit_effect_graphs(|placement, graph| {
                if !graph.auxiliary_inputs().is_empty() {
                    owners.push((placement, Arc::clone(graph)));
                }
                Ok(())
            });
        match element {
            TimelineRenderPlanElement::RegisteredTransition(plan) => {
                let unavailable = |reason| {
                    PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        reason,
                    ))
                };
                let sources = execution
                    .processor_client
                    .as_deref()
                    .ok_or_else(|| {
                        unavailable(
                            "registered Preview lost its original source transport".to_owned(),
                        )
                    })?
                    .snapshot_for_node(inputs.node())
                    .map_err(unavailable)?;
                resolved.push(ResolvedPreviewElement::RegisteredTransition {
                    plan,
                    node: node_id,
                    sources,
                });
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                if let Some(temporal) = temporal_layers.get(&solid.placement) {
                    let transform = project_preview_media_transform(
                        solid.transform,
                        &temporal.frame,
                        author_resolution,
                        target_resolution,
                    )
                    .ok_or_else(|| {
                        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                            PreviewOutputStage::TimelineEvaluation,
                            format!(
                                "temporal Solid Color {} has invalid Preview transform geometry",
                                solid.placement.clip_id
                            ),
                        ))
                    })?;
                    resolved.push(ResolvedPreviewElement::Media {
                        frame: temporal.frame.clone(),
                        opacity: solid.opacity,
                        blend_mode: solid.blend_mode,
                        transform,
                        prepared_effect_route: prepared_preview_effect_route(
                            &routes,
                            solid.placement,
                            &solid.effect_graph,
                        )?,
                        effect_graph: solid.effect_graph,
                        frame_seed: solid.frame_seed,
                    });
                } else {
                    let prepared_route = prepared_preview_heterogeneous_route(
                        &routes,
                        solid.placement,
                        &solid.effect_graph,
                    )?;
                    let layer = TimelineSolidColorLayer {
                        processor_input_plan: prepared_preview_processor_input_plan(
                            &routes,
                            solid.placement,
                            &solid.effect_graph,
                        )?,
                        color: solid.color,
                        opacity: solid.opacity,
                        blend_mode: solid.blend_mode,
                        transform: project_preview_solid_transform(
                            solid.transform,
                            author_resolution,
                            target_resolution,
                        )?,
                        effect_graph: solid.effect_graph,
                        frame_seed: solid.frame_seed,
                    };
                    resolved.push(match prepared_route {
                        Some(prepared_route) => ResolvedPreviewElement::HeterogeneousSolidColor {
                            layer,
                            prepared_route,
                        },
                        None => ResolvedPreviewElement::SolidColor(layer),
                    });
                }
            }
            TimelineRenderPlanElement::Media(media) => {
                let asset_id = media.asset_id;
                let frame = if let Some(temporal) = temporal_layers.get(&media.placement) {
                    temporal.frame.clone()
                } else {
                    let request = preview_timeline_media_request(
                        &media,
                        inputs.node(),
                        execution.closure.root(),
                    )
                    .map_err(preview_route_abort)?;
                    match (execution.media_frame)(request) {
                        PreviewTimelineMediaFrame::Ready(frame) => frame,
                        PreviewTimelineMediaFrame::Pending { wait } => {
                            return Err(PreviewTimelineAbort::Pending {
                                dependency: PreviewTimelinePendingDependency::Media {
                                    asset_id,
                                    wait,
                                },
                            });
                        }
                        PreviewTimelineMediaFrame::Unavailable { reason } => {
                            return Err(PreviewTimelineAbort::Unavailable(
                                PreviewMediaSourceRole::Current.failure(reason, asset_id),
                            ));
                        }
                    }
                };
                let transform = project_preview_media_transform(
                    media.transform,
                    &frame,
                    author_resolution,
                    target_resolution,
                )
                .ok_or_else(|| {
                    PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        format!("media {asset_id} has invalid Preview transform geometry"),
                    ))
                })?;
                resolved.push(ResolvedPreviewElement::Media {
                    frame,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    prepared_effect_route: prepared_preview_effect_route(
                        &routes,
                        media.placement,
                        &media.effect_graph,
                    )?,
                    effect_graph: media.effect_graph,
                    frame_seed: media.frame_seed,
                });
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let mut prepared_effect_route =
                    prepared_preview_effect_route(&routes, title.placement, &title.effect_graph)?;
                let (frame, transform) =
                    if let Some(temporal) = temporal_layers.get(&title.placement) {
                        let transform = project_preview_media_transform(
                            title.transform,
                            &temporal.frame,
                            author_resolution,
                            target_resolution,
                        )
                        .ok_or_else(|| {
                            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                                PreviewOutputStage::GeneratedSource,
                                "temporal title has invalid source-to-author geometry",
                            ))
                        })?;
                        (temporal.frame.clone(), transform)
                    } else {
                        resolve_basic_title_frame(
                            execution,
                            materialization,
                            &title,
                            target_resolution,
                            color_context.working_color_space(),
                            &mut prepared_effect_route,
                        )?
                    };
                resolved.push(ResolvedPreviewElement::Media {
                    frame,
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform,
                    prepared_effect_route,
                    effect_graph: title.effect_graph,
                    frame_seed: title.frame_seed,
                });
            }
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                resolved.push(ResolvedPreviewElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: prepared_preview_processor_input_plan(
                            &routes,
                            adjustment.placement,
                            &adjustment.effect_graph,
                        )?,
                        effect_graph: adjustment.effect_graph,
                        opacity: adjustment.opacity,
                        blend_policy: adjustment.blend_policy,
                        frame_seed: adjustment.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => {
                resolved.push(ResolvedPreviewElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: None,
                        effect_graph: grade.effect_graph,
                        opacity: 1.0,
                        blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                        frame_seed: grade.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                let frame = if let Some(temporal) = temporal_layers.get(&nested.placement) {
                    temporal.frame.clone()
                } else {
                    prepared_preview_nested_output(
                        inputs,
                        nested.placement,
                        PreparedVisualNestedSample::Current,
                    )?
                    .clone()
                };
                let transform = project_preview_media_transform(
                    nested.transform,
                    &frame,
                    author_resolution,
                    target_resolution,
                )
                .ok_or_else(|| {
                    PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                        PreviewOutputStage::TimelineEvaluation,
                        format!(
                            "nested Sequence {} has invalid Preview transform geometry",
                            nested.sequence_id
                        ),
                    ))
                })?;
                resolved.push(ResolvedPreviewElement::Media {
                    frame,
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    prepared_effect_route: prepared_preview_effect_route(
                        &routes,
                        nested.placement,
                        &nested.effect_graph,
                    )?,
                    effect_graph: nested.effect_graph,
                    frame_seed: nested.frame_seed,
                });
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                let left = resolve_transition_input(
                    execution,
                    inputs,
                    materialization,
                    transition.left,
                    target_resolution,
                    color_context.clone(),
                    &temporal_layers,
                )?;
                let right = resolve_transition_input(
                    execution,
                    inputs,
                    materialization,
                    transition.right,
                    target_resolution,
                    color_context.clone(),
                    &temporal_layers,
                )?;
                resolved.push(ResolvedPreviewElement::CrossDissolve {
                    left: Box::new(left),
                    right: Box::new(right),
                    progress: transition.progress as f32,
                });
            }
        }
        let element = resolved.pop().expect("one resolved element per visual plan element");
        resolved.push(bind_resolved_preview_auxiliary(
            element,
            &owners,
            inputs,
            execution.sources,
            plates,
        )?);
    }
    Ok(Some(resolved))
}

fn bind_resolved_preview_auxiliary(
    element: ResolvedPreviewElement,
    owners: &[(Option<TimelineClipExecutionRef>, Arc<CompiledEffectGraph>)],
    node_inputs: &PreviewNodeInputs<'_>,
    sources: &PreviewSourcePreparation,
    plates: &clean_plate::ResolvedPlates,
) -> Result<ResolvedPreviewElement, PreviewTimelineAbort> {
    use super::preview_auxiliary::{
        PreviewAuxiliaryEvidence, ResolvedAuxiliaryAssetEvidence, ResolvedPreviewAuxiliaryInputs,
        ResolvedPreviewAuxiliarySource,
    };
    use mondrian_renderer::TimelineAuxiliarySide::{Element, TransitionLeft, TransitionRight};

    if owners.is_empty() {
        return Ok(element);
    }
    let node = node_inputs.node();
    let refused = |detail: &str| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
            PreviewOutputStage::TimelineEvaluation,
            detail,
        ))
    };
    let resolution = node.execution_resolution();
    let canvas = (
        EffectFrameExtent::new(resolution.width, resolution.height),
        node.materialization_contract()
            .image_sampling(resolution)
            .map_err(|_| refused("auxiliary primary canvas sampling is invalid"))?,
    );
    let mut graphs = Vec::new();
    match &element {
        ResolvedPreviewElement::WithAuxiliary { .. } => return Ok(element),
        ResolvedPreviewElement::SolidColor(layer)
        | ResolvedPreviewElement::HeterogeneousSolidColor { layer, .. } => {
            graphs.push((Element, &layer.effect_graph, Some(canvas)));
        }
        ResolvedPreviewElement::Adjustment(layer) => {
            graphs.push((Element, &layer.effect_graph, Some(canvas)))
        }
        ResolvedPreviewElement::Media { frame, effect_graph, .. } => {
            graphs.push((Element, effect_graph, frame.spatial_image_domain()));
        }
        ResolvedPreviewElement::CrossDissolve { left, right, .. } => {
            for (side, input) in [(TransitionLeft, left), (TransitionRight, right)] {
                match input.as_ref() {
                    ResolvedPreviewTransitionInput::Transparent => {}
                    ResolvedPreviewTransitionInput::SolidColor(layer)
                    | ResolvedPreviewTransitionInput::HeterogeneousSolidColor { layer, .. } => {
                        graphs.push((side, &layer.effect_graph, Some(canvas)));
                    }
                    ResolvedPreviewTransitionInput::Media { frame, effect_graph, .. } => {
                        graphs.push((side, effect_graph, frame.spatial_image_domain()));
                    }
                }
            }
        }
        ResolvedPreviewElement::RegisteredTransition { .. } => {}
    }
    graphs.retain(|(_, graph, _)| !graph.auxiliary_inputs().is_empty());
    if graphs.len() != owners.len() {
        return Err(refused(
            "resolved visual element lost its planned graph occurrences",
        ));
    }
    let mut inputs = Vec::new();
    for ((side, graph, domain), (placement, planned)) in graphs.into_iter().zip(owners) {
        if !Arc::ptr_eq(graph, planned) {
            return Err(refused(
                "resolved visual element changed its planned graph occurrence",
            ));
        }
        let (primary_extent, primary_sampling) = domain
            .ok_or_else(|| refused("auxiliary consumer requires an actual primary image domain"))?;
        let mut bound = Vec::new();
        for spec in graph.auxiliary_inputs() {
            let key = PreparedVisualAuxiliaryKey::for_slot(graph, *placement, spec.slot())
                .ok_or_else(|| refused("auxiliary slot lost its frozen source binding"))?;
            if key.address == PreparedVisualAuxiliaryAddress::CleanPlate {
                let frame = plates
                    .get(&key)
                    .ok_or_else(|| refused("Clean Plate lost its completed reference window"))?;
                let domain = frame
                    .cpu_image_domain()
                    .ok_or_else(|| refused("Clean Plate lost its actual image grid"))?;
                bound.push(ResolvedPreviewAuxiliarySource {
                    slot: spec.slot(),
                    evidence: PreviewAuxiliaryEvidence::Visual(ResolvedAuxiliaryVisualEvidence {
                        address: key.address,
                        sequence_id: node.sequence_id(),
                        revision: node.sequence_revision(),
                        time: mondrian_core::VisualSourceTimeSample {
                            requested_time: node.time(),
                            source_sample: Some(mondrian_core::SourceSampleTarget::covering(
                                node.time(),
                            )),
                            out_of_range: false,
                        },
                        domain,
                        working_color_space: node.color_context().working_color_space(),
                    }),
                    frame: Some(frame.clone()),
                });
                continue;
            }
            let PreparedVisualAuxiliaryAddress::Authored(
                reference @ VisualSourceReference::Asset { .. },
            ) = key.address
            else {
                let (mut evidence, child) =
                    prepared_auxiliary_visual_evidence(node_inputs.closure(), node, key)
                        .map_err(PreviewTimelineAbort::Unavailable)?;
                let frame = match child {
                    Some(_) => match node_inputs.auxiliary_output(key) {
                        Some(PreparedPreviewVisualOutput::Nested(frame)) => Some(frame.clone()),
                        _ => {
                            return Err(refused(
                                "auxiliary visual source lost its exact materialized child",
                            ))
                        }
                    },
                    None => None,
                };
                if let Some(domain) = frame.as_ref().and_then(MediaPreviewFrame::cpu_image_domain) {
                    evidence.domain = domain;
                }
                bound.push(ResolvedPreviewAuxiliarySource {
                    slot: spec.slot(),
                    evidence: PreviewAuxiliaryEvidence::Visual(evidence),
                    frame,
                });
                continue;
            };
            let request = PreviewAuxiliaryAssetRequest {
                reference,
                sequence_time: node.time(),
                target_resolution: resolution,
                input_color: node.color_context().media_input(false),
            };
            let plan = sources
                .auxiliary
                .get(&request)
                .ok_or_else(|| refused("auxiliary execution lost its original source plan"))?;
            let frame = match &plan.media_request {
                Some(media) => match sources.media.get(media) {
                    Some(PreviewTimelineMediaFrame::Ready(frame))
                        if frame.presentation_quality() == FramePresentationQuality::Ready
                            && frame.source_key() == Some(&plan.validated_key) =>
                    {
                        Some(frame.clone())
                    }
                    _ => {
                        return Err(refused(
                            "auxiliary execution lost its original exact Ready source",
                        ))
                    }
                },
                None if plan.time.source_sample.is_none() => None,
                None => return Err(refused("auxiliary source plan omitted a required decode")),
            };
            bound.push(ResolvedPreviewAuxiliarySource {
                slot: spec.slot(),
                evidence: PreviewAuxiliaryEvidence::Asset(Box::new(
                    ResolvedAuxiliaryAssetEvidence { request, plan: plan.clone() },
                )),
                frame,
            });
        }
        inputs.push(ResolvedPreviewAuxiliaryInputs {
            graph: Arc::clone(graph),
            side,
            primary_extent,
            primary_sampling,
            sources: bound.into_boxed_slice(),
            projection_context: None,
        });
    }
    if inputs.is_empty() {
        Ok(element)
    } else {
        Ok(ResolvedPreviewElement::WithAuxiliary {
            element: Box::new(element),
            inputs: inputs.into_boxed_slice(),
        })
    }
}

fn prepared_auxiliary_visual_evidence(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    key: PreparedVisualAuxiliaryKey,
) -> Result<
    (
        ResolvedAuxiliaryVisualEvidence,
        Option<PreparedVisualFrameNodeId>,
    ),
    PreviewUnavailability,
> {
    let refused = |detail: &str| {
        PreviewUnavailability::blocked(PreviewOutputStage::TimelineEvaluation, detail)
    };
    use PreparedVisualAuxiliaryAddress::{Authored, CleanPlate, GrainSample, InputHistory};
    let sequence_id = match key.address {
        Authored(VisualSourceReference::Sequence { sequence_id, .. }) => sequence_id,
        Authored(VisualSourceReference::Clip { .. }) | InputHistory(_) => node.sequence_id(),
        CleanPlate
        | GrainSample(_)
        | Authored(VisualSourceReference::Asset { .. } | VisualSourceReference::Unbound) => {
            return Err(refused(
                "expected a visual source owned by the frame closure",
            ));
        }
    };
    let (_, source) = node
        .auxiliary_visual_sources()
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .ok_or_else(|| refused("auxiliary visual source has no exact closure binding"))?;
    let (time, revision, resolution, sampling, child) = match source {
        PreparedAuxiliaryVisualSource::Child { child, time } => {
            let source_node = closure
                .node(*child)
                .filter(|source| {
                    if source.sequence_id() != sequence_id {
                        return false;
                    }
                    let target = source.evaluation().execution_request().auxiliary_clip();
                    match key.address {
                        Authored(VisualSourceReference::Clip { clip_id, .. }) => {
                            target.is_some_and(|placement| placement.clip_id == clip_id)
                        }
                        InputHistory(_) => {
                            source.clip_effect_input().is_some()
                                && target.zip(key.placement).is_some_and(|(target, owner)| {
                                    target.clip_id == owner.clip_id
                                        && target.endpoint == owner.endpoint
                                })
                        }
                        CleanPlate | GrainSample(_) => false,
                        Authored(_) => target.is_none(),
                    }
                })
                .ok_or_else(|| {
                    refused("auxiliary visual source closure lost its expected child")
                })?;
            let resolution = source_node.execution_resolution();
            let sampling = source_node
                .materialization_contract()
                .image_sampling(resolution)
                .map_err(|_| refused("auxiliary visual source image domain is invalid"))?;
            (
                *time,
                source_node.sequence_revision(),
                resolution,
                sampling,
                Some(*child),
            )
        }
        PreparedAuxiliaryVisualSource::Transparent { time, revision, resolution, sampling } => {
            (*time, *revision, *resolution, *sampling, None)
        }
        PreparedAuxiliaryVisualSource::CleanPlate(_) => {
            return Err(refused("Clean Plate requires window materialization"));
        }
        PreparedAuxiliaryVisualSource::Unavailable(reason) => {
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "auxiliary visual source {:?} is unavailable for slot {}: {reason:?}",
                    key.address, key.slot
                ),
            ));
        }
    };
    Ok((
        ResolvedAuxiliaryVisualEvidence {
            address: key.address,
            sequence_id,
            revision,
            time,
            domain: (
                EffectFrameExtent::new(resolution.width, resolution.height),
                sampling,
            ),
            working_color_space: node.color_context().working_color_space(),
        },
        child,
    ))
}

fn collect_prepared_transition_input_source_demand(
    input: &TimelineTransitionInputPlan,
    node: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    root: PreparedVisualFrameNodeId,
    contributes: bool,
    temporal_placements: &HashSet<TimelineClipExecutionRef>,
    demands: &mut Vec<PreparedPreviewSourceDemand>,
) -> Result<(), PreviewUnavailability> {
    if transition_input_placement(input)
        .is_some_and(|placement| temporal_placements.contains(&placement))
    {
        return Ok(());
    }
    match input {
        TimelineTransitionInputPlan::Transparent
        | TimelineTransitionInputPlan::SolidColor(_)
        | TimelineTransitionInputPlan::NestedSequence(_) => {}
        TimelineTransitionInputPlan::BasicTitle(title) => demands.push(
            PreparedPreviewSourceDemand::BasicTitle(preview_timeline_title_request(
                node.materialization_contract(),
                &title.title,
                node.execution_resolution(),
                node.color_context().working_color_space(),
            )),
        ),
        TimelineTransitionInputPlan::Media(media) => {
            demands.push(PreparedPreviewSourceDemand::Media {
                request: preview_timeline_media_request(media, node, root)
                    .map_err(preview_route_unavailability)?,
                role: PreviewMediaSourceRole::Transition,
                root_composite_input: contributes && node.id() == root && media.opacity > 0.0,
            })
        }
    }
    Ok(())
}

fn transition_input_placement(
    input: &TimelineTransitionInputPlan,
) -> Option<TimelineClipExecutionRef> {
    match input {
        TimelineTransitionInputPlan::Transparent => None,
        TimelineTransitionInputPlan::Media(media) => Some(media.placement),
        TimelineTransitionInputPlan::SolidColor(solid) => Some(solid.placement),
        TimelineTransitionInputPlan::BasicTitle(title) => Some(title.placement),
        TimelineTransitionInputPlan::NestedSequence(nested) => Some(nested.placement),
    }
}

fn resolve_transition_input<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
    parent_materialization: PreparedVisualMaterializationContract,
    input: TimelineTransitionInputPlan,
    target_resolution: Resolution,
    color_context: ProgramColorContext,
    temporal_layers: &HashMap<TimelineClipExecutionRef, PreparedPreviewTemporalLayer>,
) -> Result<ResolvedPreviewTransitionInput, PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    let parent_author_resolution = parent_materialization.author_resolution();
    let routes = prepared_visual_node(execution.closure, inputs.node().id())?
        .evaluation()
        .payload()
        .clone();
    if let Some(placement) = transition_input_placement(&input)
        && let Some(temporal) = temporal_layers.get(&placement)
    {
        let (opacity, blend_mode, transform, effect_graph, frame_seed) = match &input {
            TimelineTransitionInputPlan::Media(media) => (
                media.opacity,
                media.blend_mode,
                media.transform,
                Arc::clone(&media.effect_graph),
                media.frame_seed,
            ),
            TimelineTransitionInputPlan::SolidColor(solid) => (
                solid.opacity,
                solid.blend_mode,
                solid.transform,
                Arc::clone(&solid.effect_graph),
                solid.frame_seed,
            ),
            TimelineTransitionInputPlan::NestedSequence(nested) => (
                nested.opacity,
                nested.blend_mode,
                nested.transform,
                Arc::clone(&nested.effect_graph),
                nested.frame_seed,
            ),
            TimelineTransitionInputPlan::BasicTitle(title) => (
                title.opacity,
                title.blend_mode,
                title.transform,
                Arc::clone(&title.effect_graph),
                title.frame_seed,
            ),
            TimelineTransitionInputPlan::Transparent => {
                return Err(PreviewTimelineAbort::Unavailable(
                    PreviewUnavailability::failed(
                        PreviewOutputStage::TimelineEvaluation,
                        "transparent Transition input cannot own temporal pixels",
                    ),
                ));
            }
        };
        let transform = project_preview_media_transform(
            transform,
            &temporal.frame,
            parent_author_resolution,
            target_resolution,
        )
        .ok_or_else(|| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineEvaluation,
                format!(
                    "temporal Transition input {} has invalid Preview transform geometry",
                    placement.clip_id
                ),
            ))
        })?;
        return Ok(ResolvedPreviewTransitionInput::Media {
            frame: temporal.frame.clone(),
            opacity,
            blend_mode,
            transform,
            prepared_effect_route: prepared_preview_effect_route(
                &routes,
                placement,
                &effect_graph,
            )?,
            effect_graph,
            frame_seed,
        });
    }
    Ok(match input {
        TimelineTransitionInputPlan::Transparent => ResolvedPreviewTransitionInput::Transparent,
        TimelineTransitionInputPlan::SolidColor(solid) => {
            let prepared_route = prepared_preview_heterogeneous_route(
                &routes,
                solid.placement,
                &solid.effect_graph,
            )?;
            let layer = TimelineSolidColorLayer {
                processor_input_plan: prepared_preview_processor_input_plan(
                    &routes,
                    solid.placement,
                    &solid.effect_graph,
                )?,
                color: solid.color,
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform: project_preview_solid_transform(
                    solid.transform,
                    parent_author_resolution,
                    target_resolution,
                )?,
                effect_graph: solid.effect_graph,
                frame_seed: solid.frame_seed,
            };
            match prepared_route {
                Some(prepared_route) => ResolvedPreviewTransitionInput::HeterogeneousSolidColor {
                    layer,
                    prepared_route,
                },
                None => ResolvedPreviewTransitionInput::SolidColor(layer),
            }
        }
        TimelineTransitionInputPlan::Media(media) => {
            let asset_id = media.asset_id;
            let request =
                preview_timeline_media_request(&media, inputs.node(), execution.closure.root())
                    .map_err(preview_route_abort)?;
            let frame = match (execution.media_frame)(request) {
                PreviewTimelineMediaFrame::Ready(frame) => frame,
                PreviewTimelineMediaFrame::Pending { wait } => {
                    return Err(PreviewTimelineAbort::Pending {
                        dependency: PreviewTimelinePendingDependency::Media { asset_id, wait },
                    });
                }
                PreviewTimelineMediaFrame::Unavailable { reason } => {
                    return Err(PreviewTimelineAbort::Unavailable(
                        PreviewMediaSourceRole::Transition.failure(reason, asset_id),
                    ));
                }
            };
            let transform = project_preview_media_transform(
                media.transform,
                &frame,
                parent_author_resolution,
                target_resolution,
            )
            .ok_or_else(|| {
                PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    format!("Transition media {asset_id} has invalid Preview transform geometry"),
                ))
            })?;
            ResolvedPreviewTransitionInput::Media {
                frame,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                prepared_effect_route: prepared_preview_effect_route(
                    &routes,
                    media.placement,
                    &media.effect_graph,
                )?,
                effect_graph: media.effect_graph,
                frame_seed: media.frame_seed,
            }
        }
        TimelineTransitionInputPlan::BasicTitle(title) => {
            let mut prepared_effect_route =
                prepared_preview_effect_route(&routes, title.placement, &title.effect_graph)?;
            let (frame, transform) = resolve_basic_title_frame(
                execution,
                parent_materialization,
                &title,
                target_resolution,
                color_context.working_color_space(),
                &mut prepared_effect_route,
            )?;
            ResolvedPreviewTransitionInput::Media {
                frame,
                opacity: title.opacity,
                blend_mode: title.blend_mode,
                transform,
                prepared_effect_route,
                effect_graph: title.effect_graph,
                frame_seed: title.frame_seed,
            }
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            let frame = prepared_preview_nested_output(
                inputs,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?
            .clone();
            let transform = project_preview_media_transform(
                nested.transform,
                &frame,
                parent_author_resolution,
                target_resolution,
            )
            .ok_or_else(|| {
                PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
                    PreviewOutputStage::TimelineEvaluation,
                    format!(
                        "nested Transition input {} has invalid Preview transform geometry",
                        nested.sequence_id
                    ),
                ))
            })?;
            ResolvedPreviewTransitionInput::Media {
                frame,
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                prepared_effect_route: prepared_preview_effect_route(
                    &routes,
                    nested.placement,
                    &nested.effect_graph,
                )?,
                effect_graph: nested.effect_graph,
                frame_seed: nested.frame_seed,
            }
        }
    })
}

fn preview_timeline_title_request(
    materialization: PreparedVisualMaterializationContract,
    title: &mondrian_core::EvaluatedBasicTitle,
    target_resolution: Resolution,
    working_color_space: mondrian_core::WorkingColorSpace,
) -> PreviewTimelineTitleRequest {
    PreviewTimelineTitleRequest {
        title: title.clone(),
        author_resolution: materialization.author_resolution(),
        sample_aspect_ratio: materialization.sample_aspect_ratio(),
        title_safe_margin: materialization.title_safe_margin(),
        target_resolution,
        working_color_space,
    }
}

fn resolve_basic_title_frame<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    materialization: PreparedVisualMaterializationContract,
    title: &TimelineBasicTitlePlan,
    target_resolution: Resolution,
    working_color_space: mondrian_core::WorkingColorSpace,
    route: &mut Option<Box<mondrian_renderer::PreparedTimelinePreviewEffectRoute>>,
) -> Result<(MediaPreviewFrame, [f32; 6]), PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    let author_resolution = materialization.author_resolution();
    let request = preview_timeline_title_request(
        materialization,
        &title.title,
        target_resolution,
        working_color_space,
    );
    let request_identity = request.identity();
    let raster = match (execution.title_frame)(request) {
        PreviewTimelineTitleFrame::Ready(frame) => frame,
        PreviewTimelineTitleFrame::Pending => {
            return Err(PreviewTimelineAbort::Pending {
                dependency: PreviewTimelinePendingDependency::BasicTitle(request_identity),
            });
        }
        PreviewTimelineTitleFrame::Unavailable { reason } => {
            return Err(PreviewTimelineAbort::Unavailable(reason.with_context(
                format_args!("Basic Title raster request {request_identity}"),
            )));
        }
    };
    if let Some(route) = route {
        route.bind_title_raster(&raster, target_resolution).map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::GeneratedSource,
                error.to_string(),
            ))
        })?;
    }
    let transform = project_basic_title_transform(
        title.transform,
        raster.sampled_source_to_author(),
        author_resolution,
        target_resolution,
    )
    .ok_or_else(|| {
        PreviewTimelineAbort::Unavailable(PreviewUnavailability::blocked(
            PreviewOutputStage::GeneratedSource,
            "Basic Title has invalid Preview transform geometry",
        ))
    })?;
    let frame_identity = basic_title_preview_frame_identity(&raster);
    let render_cache_source_fingerprint = raster.identity().digest();
    Ok((
        MediaPreviewFrame::from_working(
            raster.into_frame(),
            author_resolution,
            frame_identity,
            mondrian_playback::FramePresentationQuality::Ready,
            super::preview_execution::PreviewDecodeExecutionSummary::default(),
        )
        .with_render_cache_source_fingerprint(Some(render_cache_source_fingerprint)),
        transform,
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Pass the exact frozen child canvas, color, sources and execution authority together without a second context model"
)]
fn materialize_prepared_nested_node(
    sequence_id: SequenceId,
    author_resolution: Resolution,
    frame: i64,
    target_resolution: Resolution,
    materialization: PreparedVisualMaterializationContract,
    parent_working_color_space: mondrian_core::WorkingColorSpace,
    color_context: ProgramColorContext,
    resolved: Vec<ResolvedPreviewElement>,
    resolved_visual_identity: Option<mondrian_renderer::ResolvedVisualFrameIdentity>,
    scratch: &RefCell<TimelineCompositeScratch>,
    facts: &mut Vec<PreviewTimelineExecutionFact>,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
    blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
) -> Result<MediaPreviewFrame, PreviewTimelineAbort> {
    let approximate = control.allows_interactive_preview();
    let presentation_quality = if approximate {
        FramePresentationQuality::Degraded
    } else {
        resolved_preview_presentation_quality(&resolved)
    };
    let decode_execution = resolved_preview_decode_execution(&resolved);
    let nested_plan_identity = viewer_preview_cache_key_for_resolved_plan(
        sequence_id,
        target_resolution.width,
        target_resolution.height,
        &resolved,
        &color_context,
        materialization.image_sampling(target_resolution).map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineComposite,
                error.to_string(),
            ))
        })?,
    )
    .plan_identity;
    let cross_call_reusable =
        !approximate && viewer_preview_plan_allows_cross_call_reuse(&resolved);
    let mut scratch = scratch.borrow_mut();
    let output = super::preview_cpu_execution::composite_resolved_preview_working_with_inputs(
        target_resolution.width,
        target_resolution.height,
        &resolved,
        &color_context,
        materialization.image_sampling(target_resolution).map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineComposite,
                error.to_string(),
            ))
        })?,
        &mut scratch,
        control,
        inputs,
        None,
    )
    .map_err(|error| {
        *blocked = error.processor_blocked().map(Arc::clone);
        PreviewTimelineAbort::Unavailable(
            error
                .unavailability()
                .with_context(format_args!("nested Sequence {sequence_id} composition")),
        )
    })?;
    facts.push(PreviewTimelineExecutionFact::Composite(
        output.composite_diagnostics,
    ));
    facts.extend(
        output
            .input_color_diagnostics
            .into_iter()
            .map(PreviewTimelineExecutionFact::ColorTransform),
    );
    facts.push(PreviewTimelineExecutionFact::ColorStage(
        output.input_color_stage_diagnostics,
    ));
    facts.push(PreviewTimelineExecutionFact::CpuExecution(
        output.execution_durations,
    ));

    let mut working_frame = output.frame;
    if working_frame.descriptor().color_space.working() != Some(parent_working_color_space) {
        let converted = WorkingColorModule::execute_cpu(
            &working_frame,
            parent_working_color_space,
            color_context.engine().clone(),
            scratch.color_execution_mut(),
        )
        .map_err(|error| {
            PreviewTimelineAbort::Unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::InputAdaptation,
                format!(
                    "nested Sequence {} working conversion failed: {error}",
                    sequence_id
                ),
            ))
        })?;
        facts.push(PreviewTimelineExecutionFact::ColorTransform(
            converted.transform_diagnostics(),
        ));
        facts.push(PreviewTimelineExecutionFact::ColorStage(
            converted.stage_diagnostics(),
        ));
        working_frame = converted.into_frame();
    }
    let frame_identity = nested_preview_frame_identity(
        sequence_id,
        frame.max(0),
        target_resolution,
        nested_plan_identity,
        parent_working_color_space,
        &working_frame,
    );
    if let Err(reason) = control.checkpoint() {
        return Err(PreviewTimelineAbort::Unavailable(
            PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineComposite,
                format!("nested execution stopped: {reason:?}"),
            ),
        ));
    }
    Ok(MediaPreviewFrame::from_working(
        working_frame,
        author_resolution,
        frame_identity,
        presentation_quality,
        decode_execution,
    )
    .with_render_cache_source_fingerprint(
        resolved_visual_identity
            .filter(|_| !approximate)
            .map(|identity| identity.digest()),
    )
    .with_cross_call_reuse(cross_call_reusable))
}

fn preview_timeline_media_request(
    media: &TimelineMediaPlan,
    node: &mondrian_renderer::PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    root: PreparedVisualFrameNodeId,
) -> Result<PreviewTimelineMediaRequest, TimelinePreviewEffectRouteError> {
    let route = node.evaluation().payload().route_for(media.placement, &media.effect_graph)?;
    Ok(PreviewTimelineMediaRequest {
        stabilization_sources: media.effect_graph.stabilization_sources().collect(),
        asset_id: media.asset_id,
        color_space_override: media.color_space_override,
        alpha_interpretation: media.alpha_interpretation,
        picture_overrides: mondrian_core::PictureInterpretationOverrides {
            pixel_aspect_ratio: media.pixel_aspect_ratio_override,
            field_order: media.field_order_override,
        },
        source_sample: media.source_sample,
        target_resolution: node.execution_resolution(),
        input_color: node.color_context().media_input(media.auto_tone_map),
        image_scale_requirement: media.effect_graph.image_scale_requirement(),
        // This Adapter materializes non-root nodes with the existing CPU
        // compositor. Its media must be CPU-addressable even when the Clip's
        // own graph has a complete GPU route. Derive preparation, frozen keys
        // and execution requests from the same node and consumer boundary.
        cpu_working_required: node.id() != root || route.requires_cpu_working_frame(),
    })
}

fn preview_node_media_request(
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    media: &TimelineMediaPlan,
) -> Result<PreviewTimelineMediaRequest, TimelinePreviewEffectRouteError> {
    let mut request = preview_timeline_media_request(media, node, node.id())?;
    request.cpu_working_required |= node.clip_effect_input().is_some();
    Ok(request)
}

fn preview_route_unavailability(error: TimelinePreviewEffectRouteError) -> PreviewUnavailability {
    PreviewUnavailability::blocked(PreviewOutputStage::TimelineEvaluation, error.to_string())
}

fn preview_route_abort(error: TimelinePreviewEffectRouteError) -> PreviewTimelineAbort {
    PreviewTimelineAbort::Unavailable(preview_route_unavailability(error))
}

fn prepared_preview_processor_input_plan(
    routes: &PreparedTimelinePreviewEffectRoutes,
    placement: TimelineClipExecutionRef,
    graph: &mondrian_effects::CompiledEffectGraph,
) -> Result<Option<Arc<mondrian_renderer::PreparedTimelineClipInputPlan>>, PreviewTimelineAbort> {
    routes
        .processor_input_plan_for(placement, graph)
        .map(|plan| plan.cloned())
        .map_err(preview_route_abort)
}

fn prepared_preview_effect_route(
    routes: &PreparedTimelinePreviewEffectRoutes,
    placement: TimelineClipExecutionRef,
    graph: &mondrian_effects::CompiledEffectGraph,
) -> Result<Option<Box<mondrian_renderer::PreparedTimelinePreviewEffectRoute>>, PreviewTimelineAbort>
{
    let route = routes.route_for(placement, graph).map_err(preview_route_abort)?;
    Ok(
        (route.heterogeneous().is_some() || route.processor_input_plan().is_some())
            .then(|| Box::new(route.clone())),
    )
}

fn prepared_preview_heterogeneous_route(
    routes: &PreparedTimelinePreviewEffectRoutes,
    placement: TimelineClipExecutionRef,
    graph: &CompiledEffectGraph,
) -> Result<Option<Box<PreparedHeterogeneousEffectRoute>>, PreviewTimelineAbort> {
    Ok(routes
        .route_for(placement, graph)
        .map_err(preview_route_abort)?
        .heterogeneous()
        .cloned()
        .map(Box::new))
}

pub(super) fn preview_temporal_media_request(
    asset_id: AssetId,
    source_sample: mondrian_core::SourceSampleTarget,
    color_space_override: Option<ColorSpace>,
    alpha_interpretation: AlphaInterpretation,
    picture_overrides: mondrian_core::PictureInterpretationOverrides,
    auto_tone_map: bool,
    target_resolution: Resolution,
    color_context: &ProgramColorContext,
    image_scale_requirement: mondrian_effects::EffectImageScaleRequirement,
) -> PreviewTimelineMediaRequest {
    PreviewTimelineMediaRequest {
        stabilization_sources: Vec::new(),
        image_scale_requirement,
        asset_id,
        color_space_override,
        alpha_interpretation,
        picture_overrides,
        source_sample,
        target_resolution,
        input_color: color_context.media_input(auto_tone_map),
        cpu_working_required: true,
    }
}

fn nested_preview_frame_identity(
    sequence_id: SequenceId,
    frame: i64,
    target_resolution: Resolution,
    nested_plan_identity: PreviewSemanticIdentity,
    parent_working_color_space: mondrian_core::WorkingColorSpace,
    working: &CpuColorFrame,
) -> PreviewSemanticIdentity {
    let mut builder =
        PreviewSemanticIdentityBuilder::new(b"mondrian.preview.nested-sequence-frame.v2");
    sequence_id.hash(&mut builder);
    frame.hash(&mut builder);
    target_resolution.width.hash(&mut builder);
    target_resolution.height.hash(&mut builder);
    nested_plan_identity.hash(&mut builder);
    parent_working_color_space.hash(&mut builder);
    working.descriptor().hash(&mut builder);
    builder.finish_identity()
}

fn basic_title_preview_frame_identity(raster: &BasicTitleRasterFrame) -> PreviewSemanticIdentity {
    let mut builder = PreviewSemanticIdentityBuilder::new(b"mondrian.preview.basic-title-frame.v2");
    raster.identity().hash(&mut builder);
    raster.frame().descriptor().hash(&mut builder);
    for value in raster.sampled_source_to_author() {
        value.to_bits().hash(&mut builder);
    }
    builder.finish_identity()
}

#[derive(Debug)]
pub(crate) enum PreviewTimelineAbort {
    Pending {
        dependency: PreviewTimelinePendingDependency,
    },
    Unavailable(PreviewUnavailability),
}

impl From<mondrian_renderer::BasicTitleRasterError> for PreviewTimelineAbort {
    fn from(error: mondrian_renderer::BasicTitleRasterError) -> Self {
        Self::Unavailable(PreviewUnavailability::failed(
            PreviewOutputStage::GeneratedSource,
            error.to_string(),
        ))
    }
}

impl From<PreviewUnavailability> for PreviewTimelineAbort {
    fn from(reason: PreviewUnavailability) -> Self {
        Self::Unavailable(reason)
    }
}

#[cfg(test)]
pub(crate) use tests::unit_scale_test_effect;

#[cfg(test)]
#[path = "preview_timeline_execution/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "preview_timeline_execution/auxiliary_tests.rs"]
pub(crate) mod auxiliary_tests;

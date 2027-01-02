//! Two-phase finite temporal preparation for Timeline visual execution.
//!
//! Graph demand collection is pure and decode-free. Concrete Preview and
//! Export Adapters resolve every [`TimelineTemporalSourceDemand`] through
//! their existing scheduler/job infrastructure, freeze the resulting tiles in
//! `PreparedTemporalFrameSet`, and only then execute the Effect graph.

use crate::{
    PreparedVisualProgram, TimelineBasicTitlePlan, TimelineMediaPlan, TimelineNestedSequencePlan,
    TimelineRenderPlan, TimelineRenderPlanElement, TimelineSolidColorPlan,
    TimelineTransitionInputPlan,
};
use mondrian_core::timeline_data::{
    AlphaInterpretation, ClipContent, NestedColorProcessing, RenderPlanSource,
    TimelineClipExecutionRef,
};
use mondrian_core::{
    AssetId, Color, ColorSpace, ExecutionCancellationToken, MondrianError, SequenceId,
    SourceSampleTarget, TimelineTime,
};
use mondrian_effects::{
    identity_compiled_effect_graph, CompiledEffectGraph, EffectExecutionContinuity,
    EffectExecutionSession, EffectFrameExtent, EffectPixelRoi, EffectTemporalExecutionError,
    EffectTemporalExecutionOutput, EffectTemporalExecutionRequest, EffectTemporalFrameDemandBatch,
    EffectTemporalFrameProviderError, EffectTemporalFrameRequest, PreparedEffectTemporalExecution,
    PreparedTemporalFrameSet,
};
use std::sync::Arc;

const SOURCE_PIXEL_BATCH: usize = 4096;

fn hash_source_pixels(
    identity: &mut blake3::Hasher,
    pixels: &[[f32; 4]],
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<(), EffectTemporalExecutionError> {
    for block in pixels.chunks(SOURCE_PIXEL_BATCH) {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        // Preserve the existing stream of little-endian Float32 bit patterns.
        #[cfg(target_endian = "little")]
        identity.update(bytemuck::cast_slice::<[f32; 4], u8>(block));
        #[cfg(target_endian = "big")]
        for value in block.iter().flatten() {
            identity.update(&value.to_bits().to_le_bytes());
        }
    }
    Ok(())
}

/// One concrete source value required before temporal Effect execution.
#[derive(Debug, Clone)]
pub struct TimelineTemporalSourceDemand {
    /// Exact graph request this source value must satisfy.
    pub effect_request: EffectTemporalFrameRequest,
    /// Prepared placement whose canonical mapping is authoritative.
    pub placement: TimelineClipExecutionRef,
    /// Concrete source semantics to resolve into straight-alpha scene-linear
    /// Float32 pixels in the Sequence working space.
    pub source: TimelineTemporalSource,
}

/// Closed source algebra admitted by the bounded temporal production contract.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineTemporalSource {
    /// File-backed media at one exact interpreted decode target.
    Media {
        /// Frozen analysis constraints of the owning media clip.
        analysis: Option<Arc<crate::clip_motion::AnalysisEvidence>>,
        /// Stable project asset identity.
        asset_id: AssetId,
        /// Exact source time after the Clip retime and optional interpretation
        /// frame grid.
        source_sample: SourceSampleTarget,
        /// Explicit input color override, if authored.
        color_space_override: Option<ColorSpace>,
        /// Explicit alpha interpretation that must be normalized before the
        /// tile enters the frozen set.
        alpha_interpretation: AlphaInterpretation,
        /// Placement-local scan and sample-geometry interpretation.
        picture_overrides: mondrian_core::PictureInterpretationOverrides,
        /// Sequence input policy for automatic tone mapping.
        auto_tone_map: bool,
    },
    /// Child Sequence composite sampled through the parent placement.
    NestedSequence {
        /// Child Sequence identity.
        sequence_id: SequenceId,
        /// Exact child-local time from the sole Clip retime map.
        source_sample: SourceSampleTarget,
        /// Child-to-parent working-space contract.
        color_processing: NestedColorProcessing,
    },
    /// Generated constant scene-linear straight-alpha source.
    SolidColor {
        /// Authored color value.
        color: Color,
    },
    /// Original title semantics evaluated at the exact requested Clip author time.
    BasicTitle {
        /// Immutable value; physical crop geometry remains producer-owned.
        title: Arc<mondrian_core::EvaluatedBasicTitle>,
    },
}

/// One graph plus its immutable source-demand batch.
#[derive(Debug, Clone)]
pub struct TimelineTemporalDemandBatch {
    placement: TimelineClipExecutionRef,
    execution: PreparedEffectTemporalExecution,
    source_demands: Arc<[TimelineTemporalSourceDemand]>,
    title_domain: Option<TimelineTemporalTitleImageDomain>,
    role: TemporalBatchRole,
}

/// Producer work for a complete named picture before Timeline placement.
pub enum TimelinePictureSource {
    /// The Clip's current prefix still needs to run over this original source.
    Raw(crate::TimelineCompositeInputSource),
    /// The original time-expanded Clip on its producer's actual raster.
    Temporal {
        /// Complete unplaced output layout, including producer support.
        layout: mondrian_effects::EffectFloatImageLayout,
        /// Deterministic seed on the producing Clip's author clock.
        seed: i64,
        /// Scoped execution with admitted source coverage for a pixel request.
        work: Option<Box<mondrian_effects::PreparedEffectProcessorInput>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemporalBatchRole {
    CompleteClip,
    ProcessorInput,
    RawSourceTransfer,
}

/// Actual title source plane and the original canvas used to shape its crops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineTemporalTitleImageDomain {
    image: crate::BasicTitleImageDomain,
    producer_resolution: mondrian_core::Resolution,
    font_binding: [u8; 32],
}

impl TimelineTemporalTitleImageDomain {
    /// Exact static face selected by the original producer for this source wave.
    pub const fn font_fingerprint(self) -> [u8; 32] {
        self.font_binding
    }
    pub const fn image(self) -> crate::BasicTitleImageDomain {
        self.image
    }
    pub const fn producer_resolution(self) -> mondrian_core::Resolution {
        self.producer_resolution
    }
}

/// One frozen title time program, before actual raster crops bind its image domain.
#[derive(Debug, Clone)]
pub struct PreparedTimelineTemporalTitleInput {
    title: TimelineBasicTitlePlan,
    input: FrozenTimelineTemporalInput,
    materialization: crate::PreparedVisualMaterializationContract,
    producer_resolution: mondrian_core::Resolution,
}

impl PreparedTimelineTemporalTitleInput {
    /// Freeze one original endpoint's finite title work without executing DSP.
    /// The caller retains its actual source-loan/Control/CPU ownership.
    pub fn prepare(
        program: &PreparedVisualProgram,
        title: &TimelineBasicTitlePlan,
        owner: &TimelineFrameExecutionRequest,
    ) -> Result<Option<Self>, TimelineTemporalPreparationError> {
        if !clip_inputs::needs_time_expansion(&title.effect_graph) {
            return Ok(None);
        }
        let (input, _) = FrozenTimelineTemporalInput::prepare(
            program,
            title.placement,
            title.frame_seed,
            owner,
            owner.evaluation().position.time_base,
            None,
        )?;
        Ok(Some(Self {
            title: title.clone(),
            input,
            materialization: program.materialization_contract(),
            producer_resolution: mondrian_core::Resolution {
                width: owner.frame_extent().width(),
                height: owner.frame_extent().height(),
            },
        }))
    }

    /// Bind the actual crops on the caller's original execution authority. No
    /// raster or native processor is retained by this resulting semantic batch.
    pub fn bind_images(
        &self,
        owner: &TimelineFrameExecutionRequest,
        rasters: &[crate::BasicTitleRasterFrame],
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        self.bind_metadata(
            owner,
            rasters.iter().map(crate::BasicTitleRasterFrame::metadata),
            space,
        )
    }

    /// Bind the same temporal title plane using geometry alone.
    pub(crate) fn bind_metadata(
        &self,
        owner: &TimelineFrameExecutionRequest,
        metadata: impl ExactSizeIterator<Item = crate::BasicTitleRasterMetadata> + Clone,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        let domain = if self.input.sources.is_empty() {
            if metadata.len() != 0 {
                return Err(TimelineTemporalPreparationError::SourceSampling {
                    clip_id: self.title.placement.clip_id,
                    reason: "source-free title work received unexpected geometry".into(),
                });
            }
            None
        } else {
            Some(self.bind_crops(metadata, space)?)
        };
        let (extent, sampling) = if let Some(domain) = domain {
            (domain.image.extent(), domain.image.sampling())
        } else {
            (
                owner.frame_extent(),
                self.materialization.image_sampling(self.producer_resolution)?,
            )
        };
        let context = EffectTemporalExecutionRequest::new(
            owner.generation(),
            owner.continuity(),
            self.title.placement.clip_time,
            extent,
            sampling,
            extent.full_frame_roi(),
            owner.cancellation().clone(),
        )
        .with_output_frame_seed(self.title.frame_seed);
        let mut batch = self.input.bind(self.title.placement, &context)?;
        batch.title_domain = domain;
        Ok(batch)
    }

    pub const fn title(&self) -> &TimelineBasicTitlePlan {
        &self.title
    }
    pub const fn materialization_contract(&self) -> crate::PreparedVisualMaterializationContract {
        self.materialization
    }
    pub const fn producer_resolution(&self) -> mondrian_core::Resolution {
        self.producer_resolution
    }

    /// Source values are frozen from the original Program, not current pixels.
    pub fn source_samples(
        &self,
    ) -> impl ExactSizeIterator<Item = (TimelineTime, &mondrian_core::EvaluatedBasicTitle)> {
        self.input
            .program
            .source_times()
            .iter()
            .copied()
            .zip(self.input.sources.iter())
            .map(|(time, source)| {
                let TimelineTemporalSource::BasicTitle { title } = source else {
                    unreachable!("original title source algebra")
                };
                (time, title.as_ref())
            })
    }

    fn bind_crops(
        &self,
        metadata: impl ExactSizeIterator<Item = crate::BasicTitleRasterMetadata> + Clone,
        space: mondrian_core::WorkingColorSpace,
    ) -> Result<TimelineTemporalTitleImageDomain, TimelineTemporalPreparationError> {
        let fail = |reason: &str| TimelineTemporalPreparationError::SourceSampling {
            clip_id: self.title.placement.clip_id,
            reason: reason.into(),
        };
        if metadata.len() != self.input.sources.len() {
            return Err(fail("title replies do not cover the frozen source set"));
        }
        let font_binding = metadata
            .clone()
            .next()
            .ok_or_else(|| fail("title source wave has no font binding"))?
            .face_fingerprint();
        for ((_, title), crop) in self.source_samples().zip(metadata.clone()) {
            if crop.face_fingerprint() != font_binding {
                return Err(fail(
                    "title replies changed the original static font binding",
                ));
            }
            let request = crate::basic_title_raster_request_identity(
                title,
                self.materialization.author_resolution(),
                self.materialization.title_safe_margin(),
                self.producer_resolution,
                space,
                self.materialization.sample_aspect_ratio(),
            );
            if !crop.matches_request(request) {
                return Err(fail(
                    "title raster changed its frozen request or font binding",
                ));
            }
        }
        let image = crate::BasicTitleImageDomain::from_metadata(metadata).map_err(|error| {
            TimelineTemporalPreparationError::SourceSampling {
                clip_id: self.title.placement.clip_id,
                reason: error.to_string(),
            }
        })?;
        Ok(TimelineTemporalTitleImageDomain {
            image,
            producer_resolution: self.producer_resolution,
            font_binding,
        })
    }
}

/// Frozen file-input time program and source interpretation, before the
/// producer selects its pixel geometry. No pixels or second time model live here.
#[derive(Debug, Clone)]
pub struct PreparedTimelineTemporalMediaInput {
    media: TimelineMediaPlan,
    input: FrozenTimelineTemporalInput,
}

/// The frozen time program and its mapped source samples form one invariant.
/// Producers bind only geometry later; they cannot evaluate or remap time again.
#[derive(Debug, Clone)]
struct FrozenTimelineTemporalInput {
    program: mondrian_effects::PreparedEffectTemporalProgram,
    sources: Arc<[TimelineTemporalSource]>,
}

#[derive(Debug, Clone)]
struct PreparedTimelineTemporalNestedInput {
    nested: TimelineNestedSequencePlan,
    input: FrozenTimelineTemporalInput,
}

impl FrozenTimelineTemporalInput {
    fn prepare(
        program: &PreparedVisualProgram,
        placement: TimelineClipExecutionRef,
        frame_seed: i64,
        owner: &TimelineFrameExecutionRequest,
        grid: mondrian_core::Rational,
        session: Option<&mut EffectExecutionSession>,
    ) -> Result<(Self, EffectTemporalExecutionRequest), TimelineTemporalPreparationError> {
        // The output context supplies time/seed/authority only. Source geometry
        // is not known until its actual producer binds the frozen program.
        let extent = owner.frame_extent();
        let context = EffectTemporalExecutionRequest::new(
            owner.generation(),
            owner.continuity(),
            placement.clip_time,
            extent,
            program.materialization_contract().image_sampling(mondrian_core::Resolution {
                width: extent.width(),
                height: extent.height(),
            })?,
            owner.output_roi(),
            owner.cancellation().clone(),
        )
        .with_output_frame_seed(frame_seed);
        let frozen = program
            .prepare_clip_temporal_program(placement, &context, grid, session)
            .map_err(|error| TimelineTemporalPreparationError::EffectDemand {
                clip_id: placement.clip_id,
                reason: error.to_string(),
            })?;
        let sources = frozen
            .source_times()
            .iter()
            .map(|&time| program.temporal_source_at(placement, time))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((Self { program: frozen, sources: sources.into() }, context))
    }

    fn bind(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        self.bind_for(placement, request, TemporalBatchRole::CompleteClip)
    }

    fn bind_complete_raster(
        &self,
        placement: TimelineClipExecutionRef,
        frame_seed: i64,
        owner: &TimelineFrameExecutionRequest,
        (extent, sampling): (EffectFrameExtent, mondrian_core::ImageSampling),
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        let request = EffectTemporalExecutionRequest::new(
            owner.generation(),
            owner.continuity(),
            placement.clip_time,
            extent,
            sampling,
            extent.full_frame_roi(),
            owner.cancellation().clone(),
        )
        .with_output_frame_seed(frame_seed);
        self.bind(placement, &request)
    }

    fn bind_for(
        &self,
        placement: TimelineClipExecutionRef,
        request: &EffectTemporalExecutionRequest,
        role: TemporalBatchRole,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        let extent = request.frame_extent();
        if !self.sources.is_empty() && (extent.width() == 0 || extent.height() == 0) {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "actual temporal source image has an empty domain".into(),
            });
        }
        if !self.sources.is_empty()
            && self.program.image_scale_requirement()
                == mondrian_effects::EffectImageScaleRequirement::Unit
            && !request.sampling().is_unit_scale()
        {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "temporal source requires unit-scale source sampling".into(),
            });
        }
        let execution = self.program.bind_image_domain(request).map_err(|error| {
            TimelineTemporalPreparationError::EffectDemand {
                clip_id: placement.clip_id,
                reason: error.to_string(),
            }
        })?;
        let demands = execution.demands().requests();
        if (!request.output_roi().is_empty() && demands.len() != self.sources.len())
            || demands
                .iter()
                .zip(self.program.source_times())
                .any(|(demand, time)| demand.time() != *time)
        {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "image binding changed the frozen temporal source set".into(),
            });
        }
        let source_demands = demands
            .iter()
            .copied()
            .zip(self.sources.iter().cloned())
            .map(|(effect_request, source)| TimelineTemporalSourceDemand {
                effect_request,
                placement,
                source,
            })
            .collect::<Vec<_>>();
        Ok(TimelineTemporalDemandBatch {
            placement,
            execution,
            source_demands: source_demands.into(),
            title_domain: None,
            role,
        })
    }
}

impl PreparedTimelineTemporalMediaInput {
    /// Freeze an unplaced Media Clip's complete time program in its original
    /// frame authority. The source producer binds the sampled raster later.
    pub fn prepare(
        program: &PreparedVisualProgram,
        media: &TimelineMediaPlan,
        owner: &TimelineFrameExecutionRequest,
    ) -> Result<Option<Self>, TimelineTemporalPreparationError> {
        if !clip_inputs::needs_time_expansion(&media.effect_graph) {
            return Ok(None);
        }
        let (input, _) = FrozenTimelineTemporalInput::prepare(
            program,
            media.placement,
            media.frame_seed,
            owner,
            owner.evaluation().position.time_base,
            None,
        )?;
        Ok(Some(Self { media: media.clone(), input }))
    }

    /// Bind the producer's actual raster without reevaluating any Clip time.
    pub fn bind_image_domain(
        &self,
        owner: &TimelineFrameExecutionRequest,
        domain: (EffectFrameExtent, mondrian_core::ImageSampling),
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        self.input
            .bind_complete_raster(self.media.placement, self.media.frame_seed, owner, domain)
    }

    /// Original Clip plan, before backend graph lowering.
    pub const fn media(&self) -> &TimelineMediaPlan {
        &self.media
    }

    pub(crate) fn visit_auxiliary_demands<E>(
        &self,
        visit: impl FnMut(
            crate::PreparedVisualAuxiliaryKey,
            &Arc<CompiledEffectGraph>,
            mondrian_effects::EffectTemporalAuxiliaryDemand,
        ) -> Result<(), E>,
        missing: impl Fn(mondrian_effects::EffectTemporalAuxiliaryDemand) -> E,
    ) -> Result<(), E> {
        visit_temporal_auxiliary_demands(
            self.media.placement,
            self.input.program.auxiliary_demands(),
            |time| self.input.program.graph_at(time),
            visit,
            missing,
        )
    }

    /// Exact Clip instants and original mapped source samples, in DSP order.
    pub fn source_samples(
        &self,
    ) -> impl ExactSizeIterator<Item = (TimelineTime, &TimelineTemporalSource)> {
        self.input.program.source_times().iter().copied().zip(self.input.sources.iter())
    }
}

/// One ordinary compositing plan plus every temporal source batch already
/// removed from that plan.
///
/// Temporal graphs in `execution_plan` are replaced by the canonical identity
/// graph exactly once. A consumer must resolve and execute every batch before
/// lowering the corresponding placement from this plan.
#[derive(Debug, Clone)]
pub struct PreparedTimelineFrameExecution {
    request: TimelineFrameExecutionRequest,
    execution_plan: TimelineRenderPlan,
    batches: Vec<TimelineTemporalDemandBatch>,
    temporal_media_inputs: Vec<PreparedTimelineTemporalMediaInput>,
    temporal_nested_inputs: Vec<PreparedTimelineTemporalNestedInput>,
    temporal_title_inputs: Vec<PreparedTimelineTemporalTitleInput>,
    source_coverage_bytes: u64,
}

/// Cohesive scheduler and raster contract for one prepared Timeline frame.
///
/// Keeping generation, continuity, cancellation, evaluation coordinates, and
/// raster demand together prevents Preview and Export from pairing execution
/// authority from different attempts.
#[derive(Debug, Clone)]
pub struct TimelineFrameExecutionRequest {
    evaluation: crate::TimelineEvaluationRequest,
    authority: TimelineFrameExecutionAuthority,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    auxiliary_clip: Option<TimelineClipExecutionRef>,
    title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
}

/// One actual job's authority, separate from reusable semantic frame plans.
/// Replacing this value starts a new attempt; it never resumes an old wait.
#[derive(Debug, Clone)]
pub struct TimelineFrameExecutionAuthority {
    generation: u64,
    continuity: EffectExecutionContinuity,
    cancellation: ExecutionCancellationToken,
}

impl TimelineFrameExecutionAuthority {
    /// Bind the actual scheduler generation, continuity and cancellation scope.
    pub fn new(
        generation: u64,
        continuity: EffectExecutionContinuity,
        cancellation: ExecutionCancellationToken,
    ) -> Self {
        Self { generation, continuity, cancellation }
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }
    pub const fn continuity(&self) -> EffectExecutionContinuity {
        self.continuity
    }
    pub const fn cancellation(&self) -> &ExecutionCancellationToken {
        &self.cancellation
    }
}

impl TimelineFrameExecutionRequest {
    /// Bind one exact Timeline evaluation to its execution generation and
    /// raster demand.
    pub fn new(
        evaluation: crate::TimelineEvaluationRequest,
        generation: u64,
        continuity: EffectExecutionContinuity,
        frame_extent: EffectFrameExtent,
        output_roi: EffectPixelRoi,
        cancellation: ExecutionCancellationToken,
    ) -> Self {
        Self {
            evaluation,
            authority: TimelineFrameExecutionAuthority::new(generation, continuity, cancellation),
            frame_extent,
            output_roi,
            auxiliary_clip: None,
            title_assets: None,
        }
    }

    /// Exact prepared-Sequence evaluation request.
    pub const fn evaluation(&self) -> &crate::TimelineEvaluationRequest {
        &self.evaluation
    }

    /// Bind file labels from the same host snapshot as this execution request.
    pub fn with_title_assets(
        mut self,
        assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
    ) -> Self {
        self.title_assets = assets;
        self
    }

    pub(crate) fn title_assets(&self) -> Option<&mondrian_core::TitleAssetMetadata> {
        self.title_assets.as_deref()
    }

    /// Scheduler generation owning all prepared and executed work.
    pub const fn generation(&self) -> u64 {
        self.authority.generation()
    }

    /// Continuity evidence supplied by the scheduler.
    pub const fn continuity(&self) -> EffectExecutionContinuity {
        self.authority.continuity()
    }

    /// Complete output frame coordinates.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.frame_extent
    }

    /// Requested half-open output region.
    pub const fn output_roi(&self) -> EffectPixelRoi {
        self.output_roi
    }

    /// Monotonic cancellation authority for this generation.
    pub const fn cancellation(&self) -> &ExecutionCancellationToken {
        self.authority.cancellation()
    }

    /// Exact Clip-local input if this request prepares a standalone source.
    pub const fn auxiliary_clip(&self) -> Option<TimelineClipExecutionRef> {
        self.auxiliary_clip
    }

    pub(crate) fn with_auxiliary_clip(mut self, placement: TimelineClipExecutionRef) -> Self {
        self.auxiliary_clip = Some(placement);
        self
    }
}

/// Immutable Clip input semantics carried through a resolved frame and into
/// its actual CPU job. Reusable plans carry no dispatched authority. Deferred
/// invocation work may attach node facts, but `bind` always uses the actual
/// current job's authority, never authority retained by that descriptor.
#[derive(Debug, Clone)]
pub struct PreparedTimelineClipInputPlan {
    program: Arc<PreparedVisualProgram>,
    placement: TimelineClipExecutionRef,
    evaluation: crate::TimelineEvaluationRequest,
    // Exact value coordinate; the original dispatched evaluation remains the
    // authority even for off-grid or negative historical image requests.
    sequence_time: TimelineTime,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    source_context: Option<Arc<crate::PreparedVisualFrameSourceContext>>,
    // Initialization of the compositor pass that actually owns an Adjustment.
    composite_background: crate::TimelineCompositeBackground,
    // The actual entering title plane, which may be a finite-history union.
    // It is not the owner canvas or a rounded source-to-display transform.
    title_domain: Option<TimelineTemporalTitleImageDomain>,
    auxiliary_clip: Option<TimelineClipExecutionRef>,
    title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
}

mod clip_inputs;
mod processor_inputs;
pub use processor_inputs::{TimelineProcessorInputExecution, TimelineProcessorSources};

impl PreparedTimelineClipInputPlan {
    pub(crate) fn program(&self) -> &Arc<PreparedVisualProgram> {
        &self.program
    }

    pub(crate) const fn composite_background(&self) -> crate::TimelineCompositeBackground {
        self.composite_background
    }

    pub(crate) fn with_composite_background(
        mut self,
        background: crate::TimelineCompositeBackground,
    ) -> Self {
        self.composite_background = background;
        self
    }
    /// Original source-production contract from this exact frozen Program.
    /// Procedural title jobs need no decoder inventory or child-frame closure.
    pub fn materialization_contract(&self) -> crate::PreparedVisualMaterializationContract {
        self.program.materialization_contract()
    }

    pub const fn title_image_domain(&self) -> Option<TimelineTemporalTitleImageDomain> {
        self.title_domain
    }

    /// Attach the original producer's current crop before the Clip graph runs.
    pub fn with_title_raster(
        self,
        raster: &crate::BasicTitleRasterFrame,
        producer_resolution: mondrian_core::Resolution,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        self.with_title_metadata(raster.metadata(), producer_resolution)
    }

    pub fn with_title_metadata(
        self,
        metadata: crate::BasicTitleRasterMetadata,
        producer_resolution: mondrian_core::Resolution,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        let fail = |reason: String| TimelineTemporalPreparationError::SourceSampling {
            clip_id: self.placement.clip_id,
            reason,
        };
        let TimelineTemporalSource::BasicTitle { title } = self.current_source()? else {
            return Err(fail(
                "title geometry belongs to another source family".into(),
            ));
        };
        let contract = self.program.materialization_contract();
        let identity = crate::basic_title_raster_request_identity(
            &title,
            contract.author_resolution(),
            contract.title_safe_margin(),
            producer_resolution,
            metadata.working_color_space(),
            contract.sample_aspect_ratio(),
        );
        if !metadata.matches_request(identity) {
            return Err(fail(
                "title crop changed its original source request".into(),
            ));
        }
        let image = crate::BasicTitleImageDomain::from_metadata([metadata])
            .map_err(|error| fail(error.to_string()))?;
        self.with_title_image_domain(TimelineTemporalTitleImageDomain {
            image,
            producer_resolution,
            font_binding: metadata.face_fingerprint(),
        })
    }

    /// Preserve the certified plane of complete finite title work. Geometry
    /// changes only the value scope; Program, clocks and dispatch remain owned
    /// by this original plan.
    pub fn with_title_image_domain(
        mut self,
        domain: TimelineTemporalTitleImageDomain,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        let contract = self.program.materialization_contract();
        if !matches!(
            self.current_source()?,
            TimelineTemporalSource::BasicTitle { .. }
        ) || domain.producer_resolution
            != (mondrian_core::Resolution {
                width: self.frame_extent.width(),
                height: self.frame_extent.height(),
            })
            || domain.image.sampling().sample_aspect_ratio() != contract.sample_aspect_ratio()
        {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: self.placement.clip_id,
                reason: "title plane changed its original producer or sampling".into(),
            });
        }
        self.title_domain = Some(domain);
        Ok(self)
    }

    /// Invocation-local frame facts; reusable author plans leave this empty.
    pub fn source_context(&self) -> Option<&Arc<crate::PreparedVisualFrameSourceContext>> {
        self.source_context.as_ref()
    }

    pub(crate) fn with_source_context(
        mut self,
        context: Arc<crate::PreparedVisualFrameSourceContext>,
    ) -> Self {
        self.source_context = Some(context);
        self
    }

    /// Match the exact frozen input occurrence, excluding later task authority.
    /// A placement reused at another evaluation/raster must not borrow its key.
    pub fn matches_semantics(&self, other: &Self) -> bool {
        self.shares_source_origin(other)
            && self.placement.clip_time == other.placement.clip_time
            && self.sequence_time == other.sequence_time
            && self.title_domain == other.title_domain
            && self.composite_background == other.composite_background
    }

    /// Prove one frozen Clip/endpoint and original dispatched evaluation/raster,
    /// allowing different exact image instants. This is not pixel or cache
    /// equality. A producer must still validate the raw source interpretation
    /// and retain its original physical decode contract and attempt authority.
    pub fn shares_source_origin(&self, other: &Self) -> bool {
        self.shares_clip_source_origin(other) && self.shares_frame_origin(other)
    }

    /// Match a frozen Clip/endpoint and image scope across dispatched frames.
    /// This alone does not admit another frame or prove its physical recipe.
    pub fn shares_clip_source_origin(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.program, &other.program)
            && self.placement.sequence_id == other.placement.sequence_id
            && self.placement.sequence_revision == other.placement.sequence_revision
            && self.placement.clip_id == other.placement.clip_id
            && self.placement.endpoint == other.placement.endpoint
            && self.frame_extent == other.frame_extent
            && self.output_roi == other.output_roi
    }

    /// Match the original dispatched program/evaluation/raster independently
    /// of the Clip whose exact historical image is requested.
    pub fn shares_frame_origin(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.program, &other.program)
            && self.evaluation == other.evaluation
            && self.frame_extent == other.frame_extent
            && self.output_roi == other.output_roi
            && self.auxiliary_clip == other.auxiliary_clip
            && self.title_assets == other.title_assets
    }

    /// Test semantic membership in an existing prepared frame. Scheduling
    /// authority still belongs to the caller's original job and Control.
    pub fn belongs_to_frame(
        &self,
        program: &Arc<PreparedVisualProgram>,
        request: &TimelineFrameExecutionRequest,
    ) -> bool {
        Arc::ptr_eq(&self.program, program)
            && self.evaluation == *request.evaluation()
            && self.frame_extent == request.frame_extent()
            && self.output_roi == request.output_roi()
    }

    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Exact image coordinate in this frozen program, independent of dispatch.
    pub const fn sequence_time(&self) -> TimelineTime {
        self.sequence_time
    }

    /// Original raw source at this placement's bound instant, including its
    /// canonical media sampling policy rather than an inferred frame index.
    pub fn current_source(
        &self,
    ) -> Result<TimelineTemporalSource, TimelineTemporalPreparationError> {
        self.program.temporal_source_at(self.placement, self.placement.clip_time)
    }

    /// Validate ownership before a consumer admits any asynchronous source job.
    pub fn validate_source_demands(
        &self,
        batch: &TimelineTemporalDemandBatch,
    ) -> Result<(), EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        if batch.placement() != self.placement {
            return Err(unavailable(
                "source batch belongs to another Clip placement",
            ));
        }
        for demand in batch.source_demands() {
            let expected = self
                .program
                .temporal_source_at(self.placement, demand.effect_request.time())
                .map_err(|_| {
                    unavailable("source demand cannot be mapped by the original program")
                })?;
            if expected != demand.source {
                return Err(unavailable(
                    "source demand does not belong to the original program",
                ));
            }
        }
        Ok(())
    }

    /// Freeze sources already available to this CPU job. Procedural sources are
    /// evaluated from the canonical program; file/nested images must match the
    /// bound current source sample (including freeze/rate aliases). Missing history is never replaced by current
    /// pixels. A consumer with asynchronous source jobs supplies its own resolver.
    pub fn prepare_available_sources(
        &self,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&crate::CpuColorFrame>,
        working_space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if batch.placement() != self.placement {
            return Err(unavailable(
                "source batch belongs to another Clip placement",
            ));
        }
        let current_source = self
            .program
            .temporal_source_at(self.placement, self.placement.clip_time)
            .map_err(|_| unavailable("Clip has no admitted source algebra"))?;
        // Prove the whole raw-source set before allocating any of its tiles.
        for demand in batch.source_demands() {
            let expected_source = self
                .program
                .temporal_source_at(self.placement, demand.effect_request.time())
                .map_err(|_| {
                    unavailable("source demand cannot be mapped by the original program")
                })?;
            if expected_source != demand.source {
                return Err(unavailable(
                    "source demand does not belong to the original program",
                ));
            }
            match demand.source {
                TimelineTemporalSource::SolidColor { .. } => {}
                TimelineTemporalSource::Media { .. }
                | TimelineTemporalSource::NestedSequence { .. }
                | TimelineTemporalSource::BasicTitle { .. } => {
                    if demand.source != current_source {
                        return Err(unavailable(
                            "historical image requires the original source scheduler",
                        ));
                    }
                    let frame =
                        current.ok_or_else(|| unavailable("current Clip source is unavailable"))?;
                    let payload = frame.rgba_f32();
                    let extent = demand.effect_request.frame_extent();
                    if payload.width != extent.width()
                        || payload.height != extent.height()
                        || payload.sampling != demand.effect_request.sampling()
                        || payload.color_space != working_space
                    {
                        return Err(unavailable(
                            "current Clip source shape, sampling or color differs from the demand",
                        ));
                    }
                }
            }
        }
        self.prepare_sources(
            batch,
            working_space,
            &mut |_, _| {
                current
                    .cloned()
                    .ok_or_else(|| unavailable("current Clip source is unavailable"))
            },
            admit,
            control,
        )
    }

    /// Materialize canonical raw sources supplied by the actual job's producer.
    /// The resolver returns working pixels only; upstream DSP remains in the
    /// original processor bank after this source loan returns.
    pub fn prepare_sources(
        &self,
        batch: &TimelineTemporalDemandBatch,
        working_space: mondrian_core::WorkingColorSpace,
        resolve: &mut impl FnMut(
            &TimelineTemporalSourceDemand,
            &mut mondrian_effects::EffectProcessorControl<'_>,
        ) -> Result<crate::CpuColorFrame, EffectTemporalExecutionError>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        self.validate_source_demands(batch)?;
        admit(batch.effect_demands().coverage_bytes())?;
        // Only complete Clip outputs can enter the Session output cache.
        // Borrowed processor inputs and raw transfers retain validated tiles
        // in the original invocation without a cache identity.
        let mut identity =
            (batch.role == TemporalBatchRole::CompleteClip).then(blake3::Hasher::new);
        if let Some(identity) = &mut identity {
            identity.update(b"mondrian.timeline.available-processor-input.v2");
            if let Some(title) = batch.title_image_domain() {
                identity.update(&title.font_fingerprint());
                for value in title.image().origin() {
                    identity.update(&value.to_le_bytes());
                }
            }

            identity.update(
                &serde_json::to_vec(&working_space).map_err(|_| {
                    unavailable("source working-space identity is not representable")
                })?,
            );
        }
        let mut tiles = Vec::with_capacity(batch.source_demands().len());
        for demand in batch.source_demands() {
            let source_frame = match demand.source {
                TimelineTemporalSource::SolidColor { .. } => None,
                TimelineTemporalSource::Media { .. }
                | TimelineTemporalSource::NestedSequence { .. }
                | TimelineTemporalSource::BasicTitle { .. } => {
                    let frame = resolve(demand, control)?;
                    let payload = frame.rgba_f32();
                    let extent = demand.effect_request.frame_extent();
                    if payload.width != extent.width()
                        || payload.height != extent.height()
                        || payload.sampling != demand.effect_request.sampling()
                        || payload.color_space != working_space
                    {
                        return Err(unavailable(
                            "resolved source shape, sampling or color differs from the demand",
                        ));
                    }
                    Some(frame)
                }
            };
            let request = demand.effect_request;
            let roi = request.input_roi().region();
            let extent = request.frame_extent();
            let frame_seed = self
                .program
                .temporal_frame_seed_on_grid(
                    self.placement,
                    request.time(),
                    self.evaluation.position.time_base,
                )
                .map_err(|_| unavailable("source seed is outside the original evaluation grid"))?;
            if let Some(identity) = &mut identity {
                for value in [
                    request.time().numerator(),
                    request.time().denominator(),
                    frame_seed,
                ] {
                    identity.update(&value.to_le_bytes());
                }
                for value in [
                    extent.width(),
                    extent.height(),
                    roi.x(),
                    roi.y(),
                    roi.width(),
                    roi.height(),
                    request.sampling().sample_aspect_ratio().numerator(),
                    request.sampling().sample_aspect_ratio().denominator(),
                ] {
                    identity.update(&value.to_le_bytes());
                }
                for rate in request.sampling().render_scale() {
                    identity.update(&rate.num.to_le_bytes());
                    identity.update(&rate.den.to_le_bytes());
                }
            }
            let mut checkpoint =
                || control.check().map_err(|_| EffectTemporalFrameProviderError::Canceled);
            let tile = if let Some(frame) = source_frame.as_ref() {
                mondrian_effects::EffectFrameTileF32::from_working_frame(
                    frame.rgba_f32(),
                    request,
                    frame_seed,
                    &mut checkpoint,
                )
            } else {
                let TimelineTemporalSource::SolidColor { color } = demand.source else {
                    return Err(unavailable("temporal source has no working image"));
                };
                let count = (roi.width() as usize)
                    .checked_mul(roi.height() as usize)
                    .ok_or_else(|| unavailable("source ROI storage overflowed"))?;
                let mut pixels = Vec::with_capacity(count);
                let sample = [color.r, color.g, color.b, color.a];
                while pixels.len() < count {
                    checkpoint().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                    let block = (count - pixels.len()).min(SOURCE_PIXEL_BATCH);
                    pixels.resize(pixels.len() + block, sample);
                }
                mondrian_effects::EffectFrameTileF32::new_controlled(
                    request.time(),
                    extent,
                    request.sampling(),
                    roi,
                    frame_seed,
                    pixels,
                    &mut checkpoint,
                )
            }
            .map_err(|error| match error {
                EffectTemporalFrameProviderError::Canceled => {
                    EffectTemporalExecutionError::Canceled
                }
                other => other.into(),
            })?;
            if let Some(identity) = &mut identity {
                hash_source_pixels(identity, tile.pixels(), control)?;
            }
            tiles.push((request, tile));
        }
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let demands = batch.effect_demands().clone();
        match identity {
            Some(identity) => PreparedTemporalFrameSet::prepare(
                mondrian_effects::EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                    *identity.finalize().as_bytes(),
                ),
                demands,
                tiles,
            ),
            None => PreparedTemporalFrameSet::prepare_uncached(demands, tiles),
        }
        .map_err(|error| unavailable(&format!("source frame-set validation failed: {error}")))
    }

    /// Bind reusable semantics to this actual execution attempt.
    pub fn bind(
        &self,
        authority: &TimelineFrameExecutionAuthority,
    ) -> TimelineFrameExecutionRequest {
        TimelineFrameExecutionRequest {
            evaluation: self.evaluation,
            authority: authority.clone(),
            frame_extent: self.frame_extent,
            output_roi: self.output_roi,
            auxiliary_clip: self.auxiliary_clip,
            title_assets: self.title_assets.clone(),
        }
    }

    /// Loan only this placement's original program to the current Control.
    pub fn with_input_service<T, R>(
        &self,
        authority: &TimelineFrameExecutionAuthority,
        resolve: &mut R,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        run: impl FnOnce(&mut mondrian_effects::EffectProcessorControl<'_>) -> T,
    ) -> Result<T, TimelineTemporalPreparationError>
    where
        R: FnMut(
            &TimelineTemporalDemandBatch,
            &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            &mut mondrian_effects::EffectProcessorControl<'_>,
        ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>,
    {
        let owner = self.bind(authority);
        let mut forward =
            |_: Option<&PreparedTimelineClipInputPlan>,
             batch: &TimelineTemporalDemandBatch,
             admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
             control: &mut mondrian_effects::EffectProcessorControl<'_>| {
                resolve(batch, admit, control)
            };
        let mut service = self.program.clip_processor_inputs_with_scopes(
            self.placement,
            &owner,
            Some(self),
            &mut forward,
        )?;
        Ok(control.with_borrowed_input_service(&mut service, run))
    }
}

impl PreparedTimelineFrameExecution {
    pub(crate) fn for_clip_effect_input(
        request: TimelineFrameExecutionRequest,
        execution_plan: TimelineRenderPlan,
    ) -> Self {
        Self {
            request,
            execution_plan,
            batches: Vec::new(),
            temporal_media_inputs: Vec::new(),
            temporal_nested_inputs: Vec::new(),
            temporal_title_inputs: Vec::new(),
            source_coverage_bytes: 0,
        }
    }

    /// Original title values and their exact source instants, before raster work.
    pub fn temporal_title_inputs(&self) -> &[PreparedTimelineTemporalTitleInput] {
        &self.temporal_title_inputs
    }

    /// Bind actual producer crops transactionally. Pixels are not retained in
    /// this reusable semantic frame; production ownership stays with the caller.
    pub fn bind_temporal_title_images(
        &self,
        space: mondrian_core::WorkingColorSpace,
        mut rasters: impl FnMut(
            &PreparedTimelineTemporalTitleInput,
        ) -> Result<
            Vec<crate::BasicTitleRasterFrame>,
            TimelineTemporalPreparationError,
        >,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        let mut bound = self.clone();
        for input in &self.temporal_title_inputs {
            if bound.batches.iter().any(|batch| batch.placement() == input.title.placement) {
                continue;
            }
            bound.batches.push(input.bind_images(&bound.request, &rasters(input)?, space)?);
        }
        finish_temporal_image_binding(bound)
    }

    /// Original file inputs and their frozen exact time dependencies. Pixel
    /// domains remain producer-owned; no output canvas is used as an input.
    pub fn temporal_media_inputs(&self) -> &[PreparedTimelineTemporalMediaInput] {
        &self.temporal_media_inputs
    }

    /// A stripped compositing plan cannot execute until every Media input has
    /// been bound to its producer's actual image domain.
    pub fn has_unbound_temporal_media(&self) -> bool {
        self.temporal_media_inputs.iter().any(|input| {
            !self.batches.iter().any(|batch| batch.placement() == input.media.placement)
        })
    }

    pub(crate) fn has_unbound_temporal_nested(&self) -> bool {
        self.temporal_nested_inputs.iter().any(|input| {
            !self.batches.iter().any(|batch| batch.placement() == input.nested.placement)
        })
    }

    pub(crate) fn has_unbound_temporal_sources(&self) -> bool {
        self.unbound_temporal_source().is_some()
    }

    fn unbound_temporal_source(&self) -> Option<TimelineClipExecutionRef> {
        self.temporal_media_inputs
            .iter()
            .map(|input| input.media.placement)
            .chain(self.temporal_nested_inputs.iter().map(|input| input.nested.placement))
            .chain(self.temporal_title_inputs.iter().map(|input| input.title.placement))
            .find(|placement| !self.batches.iter().any(|batch| batch.placement() == *placement))
    }

    /// Bind child Program/policy geometry before sampled child edges exist.
    /// A failed binding leaves this immutable frame unchanged.
    pub(crate) fn bind_temporal_nested_image_domains(
        &self,
        mut image_domain: impl FnMut(
            &TimelineNestedSequencePlan,
        ) -> Result<
            (EffectFrameExtent, mondrian_core::ImageSampling),
            TimelineTemporalPreparationError,
        >,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        let mut bound = self.clone();
        for input in &self.temporal_nested_inputs {
            let nested = &input.nested;
            if bound.batches.iter().any(|batch| batch.placement() == nested.placement) {
                continue;
            }
            bind_temporal_image_input(
                &mut bound,
                &input.input,
                nested.placement,
                nested.frame_seed,
                image_domain(nested)?,
            )?;
        }
        finish_temporal_image_binding(bound)
    }

    /// Bind pixel demands from the same frozen time program, without author
    /// evaluation, a Session loan, source scheduling or pixel work.
    pub fn bind_temporal_media_image_domains(
        &self,
        image_domain: impl FnMut(
            &PreparedTimelineTemporalMediaInput,
        ) -> Result<
            (EffectFrameExtent, mondrian_core::ImageSampling),
            TimelineTemporalPreparationError,
        >,
    ) -> Result<Self, TimelineTemporalPreparationError> {
        bind_temporal_media_image_domains(self, image_domain)
    }

    /// Original attempt authority, retained through consumer preparation.
    pub const fn request(&self) -> &TimelineFrameExecutionRequest {
        &self.request
    }

    /// Render plan admitted only after all returned temporal batches execute.
    pub const fn execution_plan(&self) -> &TimelineRenderPlan {
        &self.execution_plan
    }

    /// Exact temporal batches in deterministic render order.
    pub fn batches(&self) -> &[TimelineTemporalDemandBatch] {
        &self.batches
    }

    /// Replace only the execution of each frozen batch. Keep the placement,
    /// role, source requests, domain and frame-attempt authority intact.
    pub(crate) fn try_bind_simulation_history<E>(
        &mut self,
        mut bind: impl FnMut(
            TimelineClipExecutionRef,
            &PreparedEffectTemporalExecution,
        ) -> Result<PreparedEffectTemporalExecution, E>,
    ) -> Result<(), E> {
        for batch in &mut self.batches {
            if batch.execution.needs_simulation_history() {
                batch.execution = bind(batch.placement, &batch.execution)?;
            }
        }
        Ok(())
    }

    /// Float32 coverage of bound batches. Media coverage is unknown until its
    /// producer-selected domain is bound; unbound frames cannot execute.
    pub const fn source_coverage_bytes(&self) -> u64 {
        self.source_coverage_bytes
    }

    /// Lower a backend plan without replacing the originating request.
    /// Evaluation identity must survive backend-specific graph rewriting.
    pub fn try_with_execution_plan(
        mut self,
        plan: TimelineRenderPlan,
    ) -> Result<Self, MondrianError> {
        let evaluation = crate::TimelineEvaluationRequest {
            position: plan.position,
            intent: plan.intent,
            settings: plan.settings,
        };
        if evaluation != *self.request.evaluation() {
            return Err(MondrianError::EffectGraphEvaluationFailed {
                reason: "backend plan changed the original frame evaluation identity".to_owned(),
            });
        }
        self.execution_plan = plan;
        Ok(self)
    }

    /// Consume complete preparation without discarding unresolved Media work.
    pub fn try_into_parts(
        self,
    ) -> Result<
        (
            TimelineFrameExecutionRequest,
            TimelineRenderPlan,
            Vec<TimelineTemporalDemandBatch>,
        ),
        TimelineTemporalPreparationError,
    > {
        if let Some(placement) = self.unbound_temporal_source() {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "temporal source image domains have not been bound".into(),
            });
        }
        Ok((self.request, self.execution_plan, self.batches))
    }
}

impl TimelineTemporalDemandBatch {
    pub(crate) fn is_complete_clip(&self) -> bool {
        self.role == TemporalBatchRole::CompleteClip
    }

    /// Common producer domain for generated title history, if present.
    pub const fn title_image_domain(&self) -> Option<TimelineTemporalTitleImageDomain> {
        self.title_domain
    }

    /// Execute a processor's upstream input on the waiting invocation's bank,
    /// Control and remaining grant. Source work must already have been resolved
    /// by the original Preview/Export scheduler into `prepared`; no decode or
    /// cache publication occurs here. `held_bytes` covers all parent backing
    /// still live beyond the prepared source coverage.
    pub fn execute_processor_input(
        &self,
        resources: &mut mondrian_effects::EffectProcessorResources<'_>,
        prepared: &mut PreparedTemporalFrameSet,
        held_bytes: usize,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        resources.execute_prepared_input_f32(&self.execution, prepared, held_bytes, control)
    }

    /// Placement whose source value enters the graph.
    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Unique compiled semantic IR that emitted these demands.
    pub fn graph(&self) -> &Arc<CompiledEffectGraph> {
        self.execution.graph()
    }

    /// Exact Effect execution request.
    pub const fn execution_request(&self) -> &EffectTemporalExecutionRequest {
        self.execution.request()
    }

    /// Exact Effect-owned demand batch used when freezing resolved tiles.
    pub const fn effect_demands(&self) -> &EffectTemporalFrameDemandBatch {
        self.execution.demands()
    }

    /// Concrete source work that Preview or Export must resolve.
    pub fn source_demands(&self) -> &[TimelineTemporalSourceDemand] {
        &self.source_demands
    }

    /// Visit only the auxiliaries used by the expanded graph, preserving author time.
    pub fn visit_auxiliary_demands<E>(
        &self,
        visit: impl FnMut(
            crate::PreparedVisualAuxiliaryKey,
            &Arc<CompiledEffectGraph>,
            mondrian_effects::EffectTemporalAuxiliaryDemand,
        ) -> Result<(), E>,
        missing: impl Fn(mondrian_effects::EffectTemporalAuxiliaryDemand) -> E,
    ) -> Result<(), E> {
        visit_temporal_auxiliary_demands(
            self.placement,
            self.execution.auxiliary_demands(),
            |time| self.execution.graph_at(time),
            visit,
            missing,
        )
    }

    /// Generation shared by the prepared main and auxiliary rasters.
    pub const fn auxiliary_demands(&self) -> &mondrian_effects::EffectTemporalAuxiliaryDemandBatch {
        self.execution.auxiliary_demands()
    }

    /// Exact frozen temporal execution these demands were prepared from.
    pub const fn execution(&self) -> &mondrian_effects::PreparedEffectTemporalExecution {
        &self.execution
    }

    /// Execute this batch with both already resolved source sets.
    pub(crate) fn execute_with_auxiliary(
        &self,
        session: &mut EffectExecutionSession,
        source: &mut PreparedTemporalFrameSet,
        auxiliary: &mut mondrian_effects::PreparedTemporalAuxiliarySet,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
        session.execute_prepared_temporal_f32_with_auxiliary(
            &self.execution,
            source,
            auxiliary,
            control,
        )
    }
}

fn visit_temporal_auxiliary_demands<'a, E>(
    placement: TimelineClipExecutionRef,
    demands: &mondrian_effects::EffectTemporalAuxiliaryDemandBatch,
    graph_at: impl Fn(TimelineTime) -> Option<&'a Arc<CompiledEffectGraph>>,
    mut visit: impl FnMut(
        crate::PreparedVisualAuxiliaryKey,
        &Arc<CompiledEffectGraph>,
        mondrian_effects::EffectTemporalAuxiliaryDemand,
    ) -> Result<(), E>,
    missing: impl Fn(mondrian_effects::EffectTemporalAuxiliaryDemand) -> E,
) -> Result<(), E> {
    for &demand in demands.demands() {
        let placement = TimelineClipExecutionRef { clip_time: demand.context_time(), ..placement };
        let graph = graph_at(demand.context_time()).ok_or_else(|| missing(demand))?;
        let key =
            crate::PreparedVisualAuxiliaryKey::for_slot(graph, Some(placement), demand.slot())
                .ok_or_else(|| missing(demand))?;
        visit(key, graph, demand)?;
    }
    Ok(())
}

impl PreparedVisualProgram {
    /// Freeze Clip input semantics without pinning a completed attempt's token.
    pub fn clip_processor_input_plan(
        self: &Arc<Self>,
        placement: TimelineClipExecutionRef,
        owner: &TimelineFrameExecutionRequest,
    ) -> Result<PreparedTimelineClipInputPlan, TimelineTemporalPreparationError> {
        self.validate_clip_input_owner(placement, owner)?;
        let sequence_time = self
            .schedule()
            .clip_to_sequence_time(placement, placement.clip_time)
            .map_err(|error| TimelineTemporalPreparationError::SourceSampling {
            clip_id: placement.clip_id,
            reason: error.to_string(),
        })?;
        self.clip_processor_input_plan_at(placement, owner, sequence_time)
    }

    /// Bind a dependency image at its exact Sequence time to an original
    /// dispatched attempt. The Clip map must attest that coordinate; no render
    /// seed or rounded frame position can substitute for it.
    pub fn clip_processor_input_plan_at(
        self: &Arc<Self>,
        placement: TimelineClipExecutionRef,
        owner: &TimelineFrameExecutionRequest,
        sequence_time: TimelineTime,
    ) -> Result<PreparedTimelineClipInputPlan, TimelineTemporalPreparationError> {
        self.validate_clip_input_owner_at(placement, owner, Some(sequence_time))?;
        Ok(PreparedTimelineClipInputPlan {
            program: Arc::clone(self),
            placement,
            evaluation: *owner.evaluation(),
            sequence_time,
            frame_extent: owner.frame_extent(),
            output_roi: owner.output_roi(),
            source_context: None,
            composite_background: crate::TimelineCompositeBackground::default(),
            title_domain: None,
            auxiliary_clip: owner.auxiliary_clip(),
            title_assets: owner.title_assets.clone(),
        })
    }

    /// Borrow the original Clip and scheduler attempt for processor Source
    /// requests. Materialization must use the consumer's existing source jobs,
    /// obtain `admit` before source backing allocation, and return frozen tiles.
    /// No Effect DSP runs in that callback; the original bank executes it after
    /// restoring the mutable service loan. No factory retains this value.
    pub fn clip_processor_inputs<'a, R>(
        &'a self,
        placement: TimelineClipExecutionRef,
        owner: &'a TimelineFrameExecutionRequest,
        resolve: &'a mut R,
    ) -> Result<
        impl mondrian_effects::EffectProcessorInputService + 'a,
        TimelineTemporalPreparationError,
    >
    where
        R: FnMut(
                &TimelineTemporalDemandBatch,
                &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                &mut mondrian_effects::EffectProcessorControl<'_>,
            ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>
            + 'a,
    {
        // This older callback knows only the original placement. Rebinding to
        // another scope requires the job's plan-aware resolver above.
        let forward =
            move |scope: Option<&PreparedTimelineClipInputPlan>,
                  batch: &TimelineTemporalDemandBatch,
                  admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
                  control: &mut mondrian_effects::EffectProcessorControl<'_>| {
                if let Some(scope) = scope
                    && (scope.placement != placement
                        || scope.evaluation != owner.evaluation
                        || scope.frame_extent != owner.frame_extent
                        || scope.output_roi != owner.output_roi)
                {
                    return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                        reason: "placement-only source callback cannot resolve a different scope"
                            .into(),
                    }
                    .into());
                }
                resolve(batch, admit, control)
            };
        self.clip_processor_inputs_with_scopes(placement, owner, None, forward)
    }

    fn clip_processor_inputs_with_scopes<'a, R>(
        &'a self,
        placement: TimelineClipExecutionRef,
        owner: &'a TimelineFrameExecutionRequest,
        scope: Option<&'a PreparedTimelineClipInputPlan>,
        resolve: R,
    ) -> Result<
        impl mondrian_effects::EffectProcessorInputService + 'a,
        TimelineTemporalPreparationError,
    >
    where
        R: processor_inputs::ClipSourceResolver + 'a,
    {
        self.validate_clip_input_owner_at(placement, owner, scope.map(|p| p.sequence_time))?;
        Ok(ClipProcessorInputs { program: self, placement, owner, scope, resolve })
    }

    fn validate_clip_input_owner(
        &self,
        placement: TimelineClipExecutionRef,
        owner: &TimelineFrameExecutionRequest,
    ) -> Result<(), TimelineTemporalPreparationError> {
        self.validate_clip_input_owner_at(placement, owner, None)
    }

    fn validate_clip_input_owner_at(
        &self,
        placement: TimelineClipExecutionRef,
        owner: &TimelineFrameExecutionRequest,
        sequence_time: Option<TimelineTime>,
    ) -> Result<(), TimelineTemporalPreparationError> {
        let sampling_error = |e: MondrianError| TimelineTemporalPreparationError::SourceSampling {
            clip_id: placement.clip_id,
            reason: e.to_string(),
        };
        if let Some(target) = owner.auxiliary_clip() {
            if placement == target {
                self.schedule().clip_content(placement).map_err(sampling_error)?;
                return Ok(());
            }
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "input service belongs to a different auxiliary Clip occurrence".into(),
            });
        }
        let actual = crate::timeline_render_plan::validate_timeline_evaluation_position(
            self.schedule(),
            owner.evaluation().position,
        )
        .map_err(sampling_error)?;
        let expected = self
            .schedule()
            .clip_to_sequence_time(placement, placement.clip_time)
            .map_err(sampling_error)?;
        if sequence_time.unwrap_or(actual) != expected {
            return Err(TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: "input service and placement belong to different evaluation instants"
                    .into(),
            });
        }
        Ok(())
    }

    /// Prepare a concrete processor's entering value at exact Clip author time.
    /// Uses the original immutable program, placement and source interpretation;
    /// the waiting processor and downstream stages are not evaluated. The batch
    /// uses the same source algebra as ordinary finite-temporal execution and
    /// must be resolved through the consumer's existing scheduler before
    /// [`TimelineTemporalDemandBatch::execute_processor_input`]. This pure
    /// planning entry does not enable native temporal capabilities.
    pub fn prepare_clip_processor_input(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &CompiledEffectGraph,
        node: mondrian_effects::EffectGraphNodeId,
        request: &EffectTemporalExecutionRequest,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        match self.schedule().clip_content(placement).map_err(|error| {
            TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: error.to_string(),
            }
        })? {
            ClipContent::BasicTitle { .. } => {
                return Err(TimelineTemporalPreparationError::BasicTitleUnsupported {
                    clip_id: placement.clip_id,
                })
            }
            ClipContent::AdjustmentLayer { .. } => {
                return Err(TimelineTemporalPreparationError::AdjustmentUnsupported {
                    clip_id: placement.clip_id,
                })
            }
            _ => {}
        }
        let execution = self
            .prepare_clip_processor_input_execution(placement, graph, node, request)
            .map_err(|error| TimelineTemporalPreparationError::EffectDemand {
                clip_id: placement.clip_id,
                reason: error.to_string(),
            })?;
        self.bind_temporal_sources(placement, execution, TemporalBatchRole::ProcessorInput)
    }

    fn bind_temporal_sources(
        &self,
        placement: TimelineClipExecutionRef,
        execution: PreparedEffectTemporalExecution,
        role: TemporalBatchRole,
    ) -> Result<TimelineTemporalDemandBatch, TimelineTemporalPreparationError> {
        let source_demands = execution
            .demands()
            .requests()
            .iter()
            .copied()
            .map(|effect_request| {
                Ok(TimelineTemporalSourceDemand {
                    effect_request,
                    placement,
                    source: self.temporal_source_at(placement, effect_request.time())?,
                })
            })
            .collect::<Result<Vec<_>, TimelineTemporalPreparationError>>()?;
        Ok(TimelineTemporalDemandBatch {
            placement,
            execution,
            source_demands: source_demands.into(),
            title_domain: None,
            role,
        })
    }

    fn temporal_source_at(
        &self,
        placement: TimelineClipExecutionRef,
        time: TimelineTime,
    ) -> Result<TimelineTemporalSource, TimelineTemporalPreparationError> {
        fn sampling_error(
            clip_id: mondrian_core::ClipId,
            error: impl std::fmt::Display,
        ) -> TimelineTemporalPreparationError {
            TimelineTemporalPreparationError::SourceSampling { clip_id, reason: error.to_string() }
        }
        let content = self
            .schedule()
            .clip_content(placement)
            .map_err(|e| sampling_error(placement.clip_id, e))?;
        Ok(match content {
            ClipContent::Media { asset_id, interpretation } => {
                let sample = self
                    .sample_clip_source(placement, time)
                    .map_err(|e| sampling_error(placement.clip_id, e))?;
                let source_sample = interpretation
                    .resolve_source_sample(sample)
                    .map_err(|e| sampling_error(placement.clip_id, e))?;
                TimelineTemporalSource::Media {
                    analysis: self.clip_analysis_evidence(placement.clip_id),
                    asset_id: *asset_id,
                    source_sample,
                    color_space_override: interpretation.color_space_override,
                    alpha_interpretation: interpretation.alpha,
                    picture_overrides: interpretation.picture_overrides(),
                    auto_tone_map: self.schedule().auto_tone_map_media(),
                }
            }
            ClipContent::NestedSequence { sequence_id, color_processing } => {
                TimelineTemporalSource::NestedSequence {
                    sequence_id: *sequence_id,
                    source_sample: self
                        .sample_clip_source(placement, time)
                        .map_err(|e| sampling_error(placement.clip_id, e))?,
                    color_processing: *color_processing,
                }
            }
            ClipContent::SolidColor { color, .. } => {
                TimelineTemporalSource::SolidColor { color: *color }
            }
            ClipContent::BasicTitle { title } => {
                let mut title =
                    title.evaluate(time).map_err(|e| sampling_error(placement.clip_id, e))?;
                title.vector_transform = self
                    .title_geometry(placement, time)
                    .map_err(|e| sampling_error(placement.clip_id, e))?;
                TimelineTemporalSource::BasicTitle { title: Arc::new(title) }
            }
            ClipContent::AdjustmentLayer { .. } => {
                return Err(TimelineTemporalPreparationError::AdjustmentUnsupported {
                    clip_id: placement.clip_id,
                })
            }
        })
    }

    /// Check a neighbor after the same retime and media interpretation used
    /// to lower its eventual decode. Hidden trim handles remain eligible.
    pub fn admits_media_grain_neighbor(
        &self,
        placement: TimelineClipExecutionRef,
        time: TimelineTime,
        available: mondrian_timeline::PictureSourceExtent,
    ) -> Result<bool, TimelineTemporalPreparationError> {
        use mondrian_core::SourceSamplingBoundary;
        use mondrian_timeline::PictureSourceExtent;

        let TimelineTemporalSource::Media { source_sample, .. } =
            self.temporal_source_at(placement, time)?
        else {
            return Ok(false);
        };
        let PictureSourceExtent::TimelineRange(range) = available else {
            return Ok(true);
        };
        let end =
            range.end().map_err(|error| TimelineTemporalPreparationError::SourceSampling {
                clip_id: placement.clip_id,
                reason: error.to_string(),
            })?;
        let time = source_sample.time();
        Ok(match source_sample.boundary() {
            SourceSamplingBoundary::Covering => range.start <= time && time < end,
            SourceSamplingBoundary::StrictPredecessor => range.start < time && time <= end,
        })
    }
}

struct ClipProcessorInputs<'a, R> {
    program: &'a PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    owner: &'a TimelineFrameExecutionRequest,
    scope: Option<&'a PreparedTimelineClipInputPlan>,
    resolve: R,
}

/// Fail-closed Timeline temporal preparation error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TimelineTemporalPreparationError {
    /// The owner canvas has no representable image sampling.
    #[error(transparent)]
    Sampling(#[from] mondrian_core::ImageSamplingError),
    /// Placement mapping or media interpretation failed.
    #[error("temporal source sampling failed for Clip {clip_id}: {reason}")]
    SourceSampling {
        /// Clip occurrence that failed.
        clip_id: mondrian_core::ClipId,
        /// Exact mapping failure.
        reason: String,
    },
    /// The one compiled graph rejected temporal demand collection.
    #[error("temporal Effect demand collection failed for Clip {clip_id}: {reason}")]
    EffectDemand {
        /// Clip occurrence that failed.
        clip_id: mondrian_core::ClipId,
        /// Exact graph admission or arithmetic failure.
        reason: String,
    },
    /// Raw processor requests require a producer-bound title image domain.
    /// Complete finite Clip work uses the separately bound original crop wave.
    #[error(
        "Clip {clip_id} is a Basic Title; raw processor input has no bound title image domain"
    )]
    BasicTitleUnsupported {
        /// Basic Title Clip.
        clip_id: mondrian_core::ClipId,
    },
    /// Adjustment Layers have the accumulated lower Timeline stack as input,
    /// not a single placement source.
    #[error(
        "Clip {clip_id} is an Adjustment Layer; temporal stack-input execution is not yet admitted"
    )]
    AdjustmentUnsupported {
        /// Adjustment Clip.
        clip_id: mondrian_core::ClipId,
    },
    /// Timeline Grade also consumes the accumulated lower Timeline stack.
    #[error("Timeline Grade temporal stack-input execution is not yet admitted")]
    TimelineGradeUnsupported,
    /// The canonical no-op graph was unavailable while lowering prepared
    /// temporal output into ordinary compositing.
    #[error("the canonical identity Effect graph is unavailable")]
    IdentityGraphUnavailable,
    /// A prepared placement did not resolve to exactly one graph value in the
    /// evaluated Render Plan.
    #[error(
        "temporal placement for Clip {clip_id} resolved to {matches} render-plan values; expected exactly one"
    )]
    PlacementResolution {
        /// Clip whose exact placement was prepared.
        clip_id: mondrian_core::ClipId,
        /// Number of exact placement matches.
        matches: usize,
    },
    /// Aggregate Float32 source coverage exceeded the platform address model.
    #[error("temporal source coverage byte size overflowed")]
    SourceCoverageSizeOverflow,
}

/// Failure while one owner Session evaluates and prepares a complete Timeline
/// frame for ordinary and finite-temporal execution.
#[derive(Debug, thiserror::Error)]
pub enum TimelineFramePreparationError {
    /// Prepared visual evaluation failed before temporal dependency planning.
    #[error("timeline visual evaluation failed: {0}")]
    Evaluation(#[source] MondrianError),
    /// Finite temporal preparation failed after ordinary plan evaluation.
    #[error(transparent)]
    Temporal(#[from] TimelineTemporalPreparationError),
}

/// Prepare immutable frame values while the enclosing invocation owns its
/// execution Session. This uses the same evaluator and temporal lowering as
/// ordinary preparation; returned work still executes on that original owner.
pub fn prepare_timeline_frame_execution_uncached(
    program: &PreparedVisualProgram,
    request: TimelineFrameExecutionRequest,
) -> Result<PreparedTimelineFrameExecution, crate::TimelineFramePreparationError> {
    let plan = crate::evaluate_prepared_visual_program(program, *request.evaluation())
        .map_err(crate::TimelineFramePreparationError::Evaluation)?;
    prepare_timeline_temporal_execution_inner(program, &plan, request, None, &mut |_, _, graph| {
        Ok(graph)
    })
    .map_err(crate::TimelineFramePreparationError::Temporal)
}

/// Collect finite temporal demands for scalar tests.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) fn prepare_timeline_temporal_execution(
    program: &PreparedVisualProgram,
    plan: &TimelineRenderPlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    prepare_timeline_temporal_execution_inner(
        program,
        plan,
        TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest {
                position: plan.position,
                intent: plan.intent,
                settings: plan.settings,
            },
            generation,
            continuity,
            frame_extent,
            output_roi,
            cancellation,
        ),
        None,
        &mut |_, _, graph| Ok(graph),
    )
}

pub(crate) type MediaEffectGraphBinder<'a> = dyn FnMut(
        &TimelineMediaPlan,
        TimelineTime,
        Arc<CompiledEffectGraph>,
    ) -> Result<Arc<CompiledEffectGraph>, String>
    + 'a;

pub(crate) fn prepare_clip_effect_input_execution(
    program: &PreparedVisualProgram,
    plan: TimelineRenderPlan,
    request: TimelineFrameExecutionRequest,
    input: &crate::PreparedClipEffectInputSample,
    bind_media_graph: &mut MediaEffectGraphBinder<'_>,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    let placement = input.sample().placement();
    let effect_error = |reason| TimelineTemporalPreparationError::EffectDemand {
        clip_id: placement.clip_id,
        reason,
    };
    let mut prepared = PreparedTimelineFrameExecution::for_clip_effect_input(request, plan);
    let [TimelineRenderPlanElement::Media(media)] = prepared.execution_plan.elements.as_mut_slice()
    else {
        if graph_requires_temporal(input.graph()) {
            return Err(effect_error(
                "historical Clip input with primary history requires a file-backed picture".into(),
            ));
        }
        return Ok(prepared);
    };
    let bind = |time, graph| bind_media_grain_graph(media, time, graph, bind_media_graph);
    if !graph_requires_temporal(&media.effect_graph)
        && !media.effect_graph.uses_source_grid_observation()
    {
        let mut bind = bind;
        media.effect_graph =
            bind(placement.clip_time, Arc::clone(&media.effect_graph)).map_err(effect_error)?;
        return Ok(prepared);
    }
    let context = media_temporal_context(program, &prepared.request, media)?;
    let frozen = input
        .prepare_temporal_program(
            program,
            &context,
            prepared.execution_plan.position.time_base,
            bind,
        )
        .map_err(|error| effect_error(error.to_string()))?;
    let sources = frozen
        .source_times()
        .iter()
        .map(|&time| program.temporal_source_at(placement, time))
        .collect::<Result<Vec<_>, _>>()?;
    if sources.is_empty() {
        let domain = fixed_grain_image_domain(&frozen)
            .map_err(effect_error)?
            .ok_or_else(|| effect_error("historical Media prefix has no source picture".into()))?;
        let execution = frozen
            .bind_image_domain(&context_for_fixed_grain(&context, domain))
            .map_err(|error| effect_error(error.to_string()))?;
        prepared.batches.push(program.bind_temporal_sources(
            placement,
            execution,
            TemporalBatchRole::CompleteClip,
        )?);
        media.effect_graph = identity_compiled_effect_graph()
            .ok_or(TimelineTemporalPreparationError::IdentityGraphUnavailable)?;
        return Ok(prepared);
    }
    let identity = identity_compiled_effect_graph()
        .ok_or(TimelineTemporalPreparationError::IdentityGraphUnavailable)?;
    prepared.temporal_media_inputs.push(PreparedTimelineTemporalMediaInput {
        media: media.clone(),
        input: FrozenTimelineTemporalInput { program: frozen, sources: sources.into() },
    });
    media.effect_graph = identity;
    Ok(prepared)
}

fn bind_media_grain_graph(
    media: &TimelineMediaPlan,
    time: TimelineTime,
    graph: Arc<CompiledEffectGraph>,
    bind: &mut MediaEffectGraphBinder<'_>,
) -> Result<Arc<CompiledEffectGraph>, String> {
    if graph.grain_calibration_requests().next().is_none() {
        return Ok(graph);
    }
    let bound = bind(media, time, graph)?;
    if bound.grain_calibration_requests().next().is_some() {
        return Err("media grain calibration was not bound".to_owned());
    }
    Ok(bound)
}

fn fixed_grain_image_domain(
    program: &mondrian_effects::PreparedEffectTemporalProgram,
) -> Result<Option<(EffectFrameExtent, mondrian_core::ImageSampling)>, String> {
    let mut domain = None;
    for demand in program.auxiliary_demands().demands() {
        let Some((_, picture)) = program
            .graph_at(demand.context_time())
            .and_then(|graph| graph.grain_sample_picture(demand.slot()))
        else {
            continue;
        };
        if domain
            .replace((picture.extent, picture.sampling))
            .is_some_and(|previous| previous != (picture.extent, picture.sampling))
        {
            return Err("fixed grain samples require one original decoded grid".to_owned());
        }
    }
    Ok(domain)
}

fn context_for_fixed_grain(
    context: &EffectTemporalExecutionRequest,
    (extent, sampling): (EffectFrameExtent, mondrian_core::ImageSampling),
) -> EffectTemporalExecutionRequest {
    EffectTemporalExecutionRequest::new(
        context.generation(),
        context.continuity(),
        context.output_time(),
        extent,
        sampling,
        extent.full_frame_roi(),
        context.cancellation().clone(),
    )
    .with_output_frame_seed(context.output_frame_seed())
}

// The output context only supplies time, seed and authority here. Media extent
// and ROI depend on the actual decoded plane and are bound separately.
fn media_temporal_context(
    program: &PreparedVisualProgram,
    request: &TimelineFrameExecutionRequest,
    media: &TimelineMediaPlan,
) -> Result<EffectTemporalExecutionRequest, TimelineTemporalPreparationError> {
    Ok(EffectTemporalExecutionRequest::new(
        request.generation(),
        request.continuity(),
        media.placement.clip_time,
        request.frame_extent(),
        program.materialization_contract().image_sampling(mondrian_core::Resolution {
            width: request.frame_extent().width(),
            height: request.frame_extent().height(),
        })?,
        request.output_roi(),
        request.cancellation().clone(),
    )
    .with_output_frame_seed(media.frame_seed))
}

pub(crate) fn prepare_timeline_temporal_execution_with_session(
    program: &PreparedVisualProgram,
    plan: &TimelineRenderPlan,
    request: TimelineFrameExecutionRequest,
    session: &mut EffectExecutionSession,
    bind_media_graph: &mut MediaEffectGraphBinder<'_>,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    prepare_timeline_temporal_execution_inner(
        program,
        plan,
        request,
        Some(session),
        bind_media_graph,
    )
}

fn prepare_timeline_temporal_execution_inner(
    program: &PreparedVisualProgram,
    plan: &TimelineRenderPlan,
    request: TimelineFrameExecutionRequest,
    mut session: Option<&mut EffectExecutionSession>,
    bind_media_graph: &mut MediaEffectGraphBinder<'_>,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    let needs_preparation = |graph: &CompiledEffectGraph| {
        graph_requires_temporal(graph)
            || graph.uses_source_grid_observation()
            || graph.grain_calibration_requests().next().is_some()
    };
    let mut execution_plan = plan.clone();
    let mut media_plans = Vec::new();
    let mut nested_plans = Vec::new();
    let mut title_plans = Vec::new();
    for element in &plan.elements {
        match element {
            TimelineRenderPlanElement::Media(media) => {
                if needs_preparation(&media.effect_graph) {
                    media_plans.push(media.clone());
                }
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                if graph_requires_temporal(&nested.effect_graph) {
                    nested_plans.push(nested.clone());
                }
            }
            TimelineRenderPlanElement::BasicTitle(title)
                if graph_requires_temporal(&title.effect_graph) =>
            {
                title_plans.push(title.clone());
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                for input in [&transition.left, &transition.right] {
                    match input {
                        TimelineTransitionInputPlan::Media(media)
                            if needs_preparation(&media.effect_graph) =>
                        {
                            media_plans.push(media.clone())
                        }
                        TimelineTransitionInputPlan::NestedSequence(nested)
                            if graph_requires_temporal(&nested.effect_graph) =>
                        {
                            nested_plans.push(nested.clone())
                        }
                        TimelineTransitionInputPlan::BasicTitle(title)
                            if graph_requires_temporal(&title.effect_graph) =>
                        {
                            title_plans.push(title.clone());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // Source producers select image domains; the output canvas is not a provisional input.
    if !media_plans.is_empty() || !nested_plans.is_empty() || !title_plans.is_empty() {
        let identity = identity_compiled_effect_graph()
            .ok_or(TimelineTemporalPreparationError::IdentityGraphUnavailable)?;
        for placement in media_plans
            .iter()
            .map(|p| p.placement)
            .chain(nested_plans.iter().map(|p| p.placement))
            .chain(title_plans.iter().map(|p| p.placement))
        {
            replace_effect_graph(
                &mut execution_plan.elements,
                placement,
                Arc::clone(&identity),
            )?;
        }
    }
    let mut temporal_media_inputs = Vec::with_capacity(media_plans.len());
    let mut temporal_nested_inputs = Vec::with_capacity(nested_plans.len());
    let mut temporal_title_inputs = Vec::with_capacity(title_plans.len());
    let mut no_source_batches = Vec::new();
    for media in media_plans {
        let observes_source_grid = media.effect_graph.uses_source_grid_observation();
        let mut bind = |time, graph| bind_media_grain_graph(&media, time, graph, bind_media_graph);
        if !graph_requires_temporal(&media.effect_graph) && !observes_source_grid {
            let graph = bind(media.placement.clip_time, Arc::clone(&media.effect_graph)).map_err(
                |reason| TimelineTemporalPreparationError::EffectDemand {
                    clip_id: media.placement.clip_id,
                    reason,
                },
            )?;
            replace_effect_graph(&mut execution_plan.elements, media.placement, graph)?;
            continue;
        }
        let context = media_temporal_context(program, &request, &media)?;
        let frozen = program
            .prepare_clip_media_frame_program(
                media.placement,
                &context,
                plan.position.time_base,
                session.as_deref_mut(),
                observes_source_grid,
                bind,
            )
            .map_err(|error| TimelineTemporalPreparationError::EffectDemand {
                clip_id: media.placement.clip_id,
                reason: error.to_string(),
            })?;
        let sources = frozen
            .source_times()
            .iter()
            .map(|&time| program.temporal_source_at(media.placement, time))
            .collect::<Result<Vec<_>, _>>()?;
        if sources.is_empty() {
            let fixed_domain = fixed_grain_image_domain(&frozen).map_err(|reason| {
                TimelineTemporalPreparationError::EffectDemand {
                    clip_id: media.placement.clip_id,
                    reason,
                }
            })?;
            let context = fixed_domain.map_or(context.clone(), |domain| {
                context_for_fixed_grain(&context, domain)
            });
            let execution = frozen.bind_image_domain(&context).map_err(|error| {
                TimelineTemporalPreparationError::EffectDemand {
                    clip_id: media.placement.clip_id,
                    reason: error.to_string(),
                }
            })?;
            no_source_batches.push(program.bind_temporal_sources(
                media.placement,
                execution,
                TemporalBatchRole::CompleteClip,
            )?);
        } else {
            temporal_media_inputs.push(PreparedTimelineTemporalMediaInput {
                media,
                input: FrozenTimelineTemporalInput { program: frozen, sources: sources.into() },
            });
        }
    }
    for nested in nested_plans {
        let (input, context) = FrozenTimelineTemporalInput::prepare(
            program,
            nested.placement,
            nested.frame_seed,
            &request,
            plan.position.time_base,
            session.as_deref_mut(),
        )?;
        if input.sources.is_empty() {
            no_source_batches.push(input.bind(nested.placement, &context)?);
        } else {
            temporal_nested_inputs.push(PreparedTimelineTemporalNestedInput { nested, input });
        }
    }
    for title in title_plans {
        let (input, context) = FrozenTimelineTemporalInput::prepare(
            program,
            title.placement,
            title.frame_seed,
            &request,
            plan.position.time_base,
            session.as_deref_mut(),
        )?;
        if input.sources.is_empty() {
            no_source_batches.push(input.bind(title.placement, &context)?);
        } else {
            temporal_title_inputs.push(PreparedTimelineTemporalTitleInput {
                title,
                input,
                materialization: program.materialization_contract(),
                producer_resolution: mondrian_core::Resolution {
                    width: request.frame_extent().width(),
                    height: request.frame_extent().height(),
                },
            });
        }
    }
    let mut batches = collect_timeline_temporal_demands_inner(
        program,
        &execution_plan,
        request.generation(),
        request.continuity(),
        request.frame_extent(),
        request.output_roi(),
        request.cancellation().clone(),
        session,
    )?;
    let source_coverage_bytes = batches.iter().try_fold(0_u64, |total, batch| {
        u64::try_from(batch.effect_demands().coverage_bytes())
            .ok()
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or(TimelineTemporalPreparationError::SourceCoverageSizeOverflow)
    })?;
    if !batches.is_empty() {
        let identity = identity_compiled_effect_graph()
            .ok_or(TimelineTemporalPreparationError::IdentityGraphUnavailable)?;
        for batch in &batches {
            replace_effect_graph(
                &mut execution_plan.elements,
                batch.placement(),
                Arc::clone(&identity),
            )?;
        }
    }
    batches.extend(no_source_batches);
    batches.sort_by_key(|batch| temporal_placement_order(&execution_plan, batch.placement()));
    Ok(PreparedTimelineFrameExecution {
        request,
        execution_plan,
        batches,
        temporal_media_inputs,
        temporal_nested_inputs,
        temporal_title_inputs,
        source_coverage_bytes,
    })
}

/// Bind file-image domains after the consumer has selected its actual
/// decoded representation. The Sequence output request and ordinary plan stay
/// unchanged; every batch binds the already-frozen time-expanded program.
fn bind_temporal_media_image_domains(
    frame: &PreparedTimelineFrameExecution,
    mut image_domain: impl FnMut(
        &PreparedTimelineTemporalMediaInput,
    ) -> Result<
        (EffectFrameExtent, mondrian_core::ImageSampling),
        TimelineTemporalPreparationError,
    >,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    let mut bound = frame.clone();
    for input in &frame.temporal_media_inputs {
        let media = input.media();
        if bound.batches.iter().any(|batch| batch.placement() == media.placement) {
            continue;
        }
        bind_temporal_image_input(
            &mut bound,
            &input.input,
            media.placement,
            media.frame_seed,
            image_domain(input)?,
        )?;
    }
    finish_temporal_image_binding(bound)
}

fn bind_temporal_image_input(
    frame: &mut PreparedTimelineFrameExecution,
    input: &FrozenTimelineTemporalInput,
    placement: TimelineClipExecutionRef,
    frame_seed: i64,
    domain: (EffectFrameExtent, mondrian_core::ImageSampling),
) -> Result<(), TimelineTemporalPreparationError> {
    let batch = input.bind_complete_raster(placement, frame_seed, frame.request(), domain)?;
    frame.batches.push(batch);
    Ok(())
}

fn finish_temporal_image_binding(
    mut frame: PreparedTimelineFrameExecution,
) -> Result<PreparedTimelineFrameExecution, TimelineTemporalPreparationError> {
    // Late image binding preserves canonical element/transition-endpoint order.
    frame
        .batches
        .sort_by_key(|batch| temporal_placement_order(&frame.execution_plan, batch.placement()));
    frame.source_coverage_bytes = frame.batches.iter().try_fold(0_u64, |total, batch| {
        u64::try_from(batch.effect_demands().coverage_bytes())
            .ok()
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or(TimelineTemporalPreparationError::SourceCoverageSizeOverflow)
    })?;
    Ok(frame)
}

fn temporal_placement_order(
    plan: &TimelineRenderPlan,
    placement: TimelineClipExecutionRef,
) -> usize {
    for (index, element) in plan.elements.iter().enumerate() {
        let direct = match element {
            TimelineRenderPlanElement::Media(input) => Some(input.placement),
            TimelineRenderPlanElement::NestedSequence(input) => Some(input.placement),
            TimelineRenderPlanElement::SolidColor(input) => Some(input.placement),
            TimelineRenderPlanElement::BasicTitle(input) => Some(input.placement),
            _ => None,
        };
        if direct == Some(placement) {
            return index * 2;
        }
        if let TimelineRenderPlanElement::CrossDissolve(transition) = element {
            for (side, input) in [&transition.left, &transition.right].into_iter().enumerate() {
                let candidate = match input {
                    TimelineTransitionInputPlan::Media(input) => Some(input.placement),
                    TimelineTransitionInputPlan::NestedSequence(input) => Some(input.placement),
                    TimelineTransitionInputPlan::SolidColor(input) => Some(input.placement),
                    TimelineTransitionInputPlan::BasicTitle(input) => Some(input.placement),
                    _ => None,
                };
                if candidate == Some(placement) {
                    return index * 2 + side;
                }
            }
        }
    }
    usize::MAX
}

/// Collect all admitted finite temporal source batches in deterministic render
/// order without resolving media.
#[cfg(test)]
pub(crate) fn collect_timeline_temporal_demands(
    program: &PreparedVisualProgram,
    plan: &TimelineRenderPlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
) -> Result<Vec<TimelineTemporalDemandBatch>, TimelineTemporalPreparationError> {
    collect_timeline_temporal_demands_inner(
        program,
        plan,
        generation,
        continuity,
        frame_extent,
        output_roi,
        cancellation,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_timeline_temporal_demands_inner(
    program: &PreparedVisualProgram,
    plan: &TimelineRenderPlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
    mut session: Option<&mut EffectExecutionSession>,
) -> Result<Vec<TimelineTemporalDemandBatch>, TimelineTemporalPreparationError> {
    let mut batches = Vec::new();
    for element in &plan.elements {
        match element {
            TimelineRenderPlanElement::Media(media) => collect_media_batch(
                &mut batches,
                program,
                plan.position.time_base,
                media,
                generation,
                continuity,
                frame_extent,
                output_roi,
                cancellation.clone(),
                session.as_deref_mut(),
            )?,
            TimelineRenderPlanElement::NestedSequence(nested) => collect_nested_batch(
                &mut batches,
                program,
                plan.position.time_base,
                nested,
                generation,
                continuity,
                frame_extent,
                output_roi,
                cancellation.clone(),
                session.as_deref_mut(),
            )?,
            TimelineRenderPlanElement::SolidColor(solid) => collect_solid_batch(
                &mut batches,
                program,
                plan.position.time_base,
                solid,
                generation,
                continuity,
                frame_extent,
                output_roi,
                cancellation.clone(),
                session.as_deref_mut(),
            )?,
            TimelineRenderPlanElement::BasicTitle(title) => {
                reject_temporal_title(title)?;
            }
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                if graph_requires_temporal(&adjustment.effect_graph) {
                    return Err(TimelineTemporalPreparationError::AdjustmentUnsupported {
                        clip_id: adjustment.placement.clip_id,
                    });
                }
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => {
                if graph_requires_temporal(&grade.effect_graph) {
                    return Err(TimelineTemporalPreparationError::TimelineGradeUnsupported);
                }
            }
            // Named endpoints are requested from the original invocation's
            // service, not eagerly frozen at this output frame's Clip time.
            TimelineRenderPlanElement::RegisteredTransition(_) => {}
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                for input in [&transition.left, &transition.right] {
                    match input {
                        TimelineTransitionInputPlan::Transparent => {}
                        TimelineTransitionInputPlan::Media(media) => collect_media_batch(
                            &mut batches,
                            program,
                            plan.position.time_base,
                            media,
                            generation,
                            continuity,
                            frame_extent,
                            output_roi,
                            cancellation.clone(),
                            session.as_deref_mut(),
                        )?,
                        TimelineTransitionInputPlan::NestedSequence(nested) => {
                            collect_nested_batch(
                                &mut batches,
                                program,
                                plan.position.time_base,
                                nested,
                                generation,
                                continuity,
                                frame_extent,
                                output_roi,
                                cancellation.clone(),
                                session.as_deref_mut(),
                            )?
                        }
                        TimelineTransitionInputPlan::SolidColor(solid) => collect_solid_batch(
                            &mut batches,
                            program,
                            plan.position.time_base,
                            solid,
                            generation,
                            continuity,
                            frame_extent,
                            output_roi,
                            cancellation.clone(),
                            session.as_deref_mut(),
                        )?,
                        TimelineTransitionInputPlan::BasicTitle(title) => {
                            reject_temporal_title(title)?;
                        }
                    }
                }
            }
        }
    }
    Ok(batches)
}

/// Execute one already-frozen Timeline temporal batch.
///
/// This function cannot resolve a missing frame: the only provider it accepts
/// is the immutable prepared set.
pub(crate) fn execute_prepared_timeline_temporal_batch(
    session: &mut EffectExecutionSession,
    batch: &TimelineTemporalDemandBatch,
    prepared: &mut PreparedTemporalFrameSet,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    session.execute_prepared_temporal_f32(&batch.execution, prepared)
}

pub(crate) fn execute_prepared_timeline_temporal_batch_with_control(
    session: &mut EffectExecutionSession,
    batch: &TimelineTemporalDemandBatch,
    prepared: &mut PreparedTemporalFrameSet,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectTemporalExecutionOutput, EffectTemporalExecutionError> {
    session.execute_prepared_temporal_f32_with_control(&batch.execution, prepared, control)
}

#[allow(clippy::too_many_arguments)]
fn collect_media_batch(
    batches: &mut Vec<TimelineTemporalDemandBatch>,
    program: &PreparedVisualProgram,
    grid: mondrian_core::Rational,
    media: &TimelineMediaPlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
    session: Option<&mut EffectExecutionSession>,
) -> Result<(), TimelineTemporalPreparationError> {
    if !graph_requires_temporal(&media.effect_graph) {
        return Ok(());
    }
    collect_batch(
        batches,
        program,
        grid,
        media.placement,
        generation,
        continuity,
        frame_extent,
        output_roi,
        media.frame_seed,
        cancellation,
        session,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_nested_batch(
    batches: &mut Vec<TimelineTemporalDemandBatch>,
    program: &PreparedVisualProgram,
    grid: mondrian_core::Rational,
    nested: &TimelineNestedSequencePlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
    session: Option<&mut EffectExecutionSession>,
) -> Result<(), TimelineTemporalPreparationError> {
    if !graph_requires_temporal(&nested.effect_graph) {
        return Ok(());
    }
    collect_batch(
        batches,
        program,
        grid,
        nested.placement,
        generation,
        continuity,
        frame_extent,
        output_roi,
        nested.frame_seed,
        cancellation,
        session,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_solid_batch(
    batches: &mut Vec<TimelineTemporalDemandBatch>,
    program: &PreparedVisualProgram,
    grid: mondrian_core::Rational,
    solid: &TimelineSolidColorPlan,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    cancellation: ExecutionCancellationToken,
    session: Option<&mut EffectExecutionSession>,
) -> Result<(), TimelineTemporalPreparationError> {
    if !graph_requires_temporal(&solid.effect_graph) {
        return Ok(());
    }
    collect_batch(
        batches,
        program,
        grid,
        solid.placement,
        generation,
        continuity,
        frame_extent,
        output_roi,
        solid.frame_seed,
        cancellation,
        session,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_batch(
    batches: &mut Vec<TimelineTemporalDemandBatch>,
    program: &PreparedVisualProgram,
    grid: mondrian_core::Rational,
    placement: TimelineClipExecutionRef,
    generation: u64,
    continuity: EffectExecutionContinuity,
    frame_extent: EffectFrameExtent,
    output_roi: EffectPixelRoi,
    output_frame_seed: i64,
    cancellation: ExecutionCancellationToken,
    session: Option<&mut EffectExecutionSession>,
) -> Result<(), TimelineTemporalPreparationError> {
    let execution = EffectTemporalExecutionRequest::new(
        generation,
        continuity,
        placement.clip_time,
        frame_extent,
        program.materialization_contract().image_sampling(mondrian_core::Resolution {
            width: frame_extent.width(),
            height: frame_extent.height(),
        })?,
        output_roi,
        cancellation,
    )
    .with_output_frame_seed(output_frame_seed);
    let prepared = match session {
        Some(session) => program
            .prepare_clip_temporal_execution_with_session(placement, &execution, grid, session),
        None => program.prepare_clip_temporal_execution(placement, &execution, grid),
    }
    .map_err(|error| TimelineTemporalPreparationError::EffectDemand {
        clip_id: placement.clip_id,
        reason: error.to_string(),
    })?;
    batches.push(program.bind_temporal_sources(
        placement,
        prepared,
        TemporalBatchRole::CompleteClip,
    )?);
    Ok(())
}

fn reject_temporal_title(
    title: &TimelineBasicTitlePlan,
) -> Result<(), TimelineTemporalPreparationError> {
    if graph_requires_temporal(&title.effect_graph) {
        Err(TimelineTemporalPreparationError::BasicTitleUnsupported {
            clip_id: title.placement.clip_id,
        })
    } else {
        Ok(())
    }
}

fn graph_requires_temporal(graph: &CompiledEffectGraph) -> bool {
    graph.requires_primary_temporal_execution()
}

pub(crate) fn replace_effect_graph(
    elements: &mut [TimelineRenderPlanElement],
    placement: TimelineClipExecutionRef,
    replacement: Arc<CompiledEffectGraph>,
) -> Result<(), TimelineTemporalPreparationError> {
    let mut matches = 0usize;
    for element in elements {
        match element {
            TimelineRenderPlanElement::Media(media) if media.placement == placement => {
                media.effect_graph = Arc::clone(&replacement);
                matches += 1;
            }
            TimelineRenderPlanElement::Adjustment(adjustment)
                if adjustment.placement == placement =>
            {
                adjustment.effect_graph = Arc::clone(&replacement);
                matches += 1;
            }
            TimelineRenderPlanElement::SolidColor(solid) if solid.placement == placement => {
                solid.effect_graph = Arc::clone(&replacement);
                matches += 1;
            }
            TimelineRenderPlanElement::BasicTitle(title) if title.placement == placement => {
                title.effect_graph = Arc::clone(&replacement);
                matches += 1;
            }
            TimelineRenderPlanElement::NestedSequence(nested) if nested.placement == placement => {
                nested.effect_graph = Arc::clone(&replacement);
                matches += 1;
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                for input in [&mut transition.left, &mut transition.right] {
                    match input {
                        TimelineTransitionInputPlan::Media(media)
                            if media.placement == placement =>
                        {
                            media.effect_graph = Arc::clone(&replacement);
                            matches += 1;
                        }
                        TimelineTransitionInputPlan::SolidColor(solid)
                            if solid.placement == placement =>
                        {
                            solid.effect_graph = Arc::clone(&replacement);
                            matches += 1;
                        }
                        TimelineTransitionInputPlan::BasicTitle(title)
                            if title.placement == placement =>
                        {
                            title.effect_graph = Arc::clone(&replacement);
                            matches += 1;
                        }
                        TimelineTransitionInputPlan::NestedSequence(nested)
                            if nested.placement == placement =>
                        {
                            nested.effect_graph = Arc::clone(&replacement);
                            matches += 1;
                        }
                        TimelineTransitionInputPlan::Transparent
                        | TimelineTransitionInputPlan::Media(_)
                        | TimelineTransitionInputPlan::SolidColor(_)
                        | TimelineTransitionInputPlan::BasicTitle(_)
                        | TimelineTransitionInputPlan::NestedSequence(_) => {}
                    }
                }
            }
            TimelineRenderPlanElement::Media(_)
            | TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::BasicTitle(_)
            | TimelineRenderPlanElement::NestedSequence(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }
    if matches == 1 {
        Ok(())
    } else {
        Err(TimelineTemporalPreparationError::PlacementResolution {
            clip_id: placement.clip_id,
            matches,
        })
    }
}

#[cfg(test)]
#[path = "timeline_processor_input_tests.rs"]
mod processor_input_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate_prepared_visual_program;
    use mondrian_core::mask_data::{MaskComponent, MaskEvaluation, MaskShape};
    use mondrian_core::timeline_data::{ClipContent, MediaInterpretation};
    use mondrian_core::{BlendMode, ColorSpace, FramePosition, Rational, TimeScale};
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContract, EffectExecutionModes, EffectExecutionSessionConfig,
        EffectFrameTileF32, EffectGraphTopology, EffectNode, EffectNodeExt, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectTemporalSourceIdentity, EffectTemporalSpan, EffectType,
    };
    use mondrian_timeline::{Clip, Sequence, Track};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn source_pixel_batches_preserve_canonical_digest() {
        let mut pixels = vec![[-0.0f32, 0.25, 2.0, 1.0]; SOURCE_PIXEL_BATCH + 1];
        pixels[SOURCE_PIXEL_BATCH] = [0.5, -2.0, 0.75, 0.0];
        let mut per_sample = blake3::Hasher::new();
        for value in pixels.iter().flatten() {
            per_sample.update(&value.to_bits().to_le_bytes());
        }
        let mut batched = blake3::Hasher::new();
        hash_source_pixels(
            &mut batched,
            &pixels,
            &mut mondrian_effects::EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(batched.finalize(), per_sample.finalize());
    }

    fn temporal_effect(offset: TimelineTime) -> EffectNode {
        temporal_sample_effect(TimelineTime::ZERO.checked_sub(offset).expect("past offset"))
    }

    pub(super) fn temporal_sample_effect(sample_offset: TimelineTime) -> EffectNode {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let effect_type = EffectType::External(format!("test.timeline.temporal.{id}"));
        let temporal_input = if sample_offset.is_negative() {
            EffectTemporalInputExtent {
                past: EffectTemporalSpan::Finite(
                    TimelineTime::ZERO.checked_sub(sample_offset).expect("finite past duration"),
                ),
                future: EffectTemporalSpan::None,
            }
        } else {
            EffectTemporalInputExtent {
                past: EffectTemporalSpan::None,
                future: if sample_offset.is_zero() {
                    EffectTemporalSpan::None
                } else {
                    EffectTemporalSpan::Finite(sample_offset)
                },
            }
        };
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Timeline temporal test",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Deterministic,
                state_model: EffectStateModel::Stateless,
                temporal_input,
                roi_propagation: EffectRoiPropagation::PixelLocal,
                resource_lifetime: EffectResourceLifetime::Frame,
                topology: EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend { sample_offset, mix: 0.25 });
                Ok(())
            })),
        )
        .expect("register temporal test definition");
        EffectNode::new(effect_type)
    }

    fn temporal_dag_effect(offset: TimelineTime) -> EffectNode {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let effect_type = EffectType::External(format!("test.timeline.temporal-dag.{id}"));
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Timeline temporal DAG test",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Deterministic,
                state_model: EffectStateModel::Stateless,
                temporal_input: EffectTemporalInputExtent {
                    past: EffectTemporalSpan::Finite(offset),
                    future: EffectTemporalSpan::None,
                },
                roi_propagation: EffectRoiPropagation::PixelLocal,
                resource_lifetime: EffectResourceLifetime::Frame,
                topology: EffectGraphTopology::GeneralDag,
            })
            .with_branching_graph_builder(Arc::new(move |_, _, graph| {
                let mixed = graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: TimelineTime::ZERO.checked_sub(offset).expect("past offset"),
                    mix: 0.25,
                });
                let left = graph.add_unary_from(
                    mixed,
                    EffectRenderOp::ColorAdjust {
                        exposure: 0.25,
                        contrast: 1.0,
                        saturation: 1.0,
                        working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                    },
                );
                let right = graph.add_unary_from(
                    mixed,
                    EffectRenderOp::Vignette { intensity: 0.4, feather: 0.6 },
                );
                let output = graph.add_blend(left, right, BlendMode::Normal, 0.5);
                graph.set_current_output(output);
                Ok(())
            })),
        )
        .expect("register temporal DAG test definition");
        EffectNode::new(effect_type)
    }

    fn sampled_dynamic_topology_effect() -> EffectNode {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let effect_type = EffectType::External(format!("test.timeline.dynamic-topology.{id}"));
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Timeline dynamic topology test",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                determinism: EffectDeterminism::Deterministic,
                state_model: EffectStateModel::Stateless,
                temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
                roi_propagation: EffectRoiPropagation::PixelLocal,
                resource_lifetime: EffectResourceLifetime::Frame,
                topology: EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(Arc::new(|_, context, graph| {
                if context.time >= TimelineTime::new(1, 2).expect("sample threshold") {
                    graph.append_unary(EffectRenderOp::ColorAdjust {
                        exposure: 0.25,
                        contrast: 1.0,
                        saturation: 1.0,
                        working_color_space: mondrian_core::WorkingColorSpace::LinearRec709,
                    });
                }
                if context.time >= TimelineTime::ONE {
                    graph.append_unary(EffectRenderOp::Vignette { intensity: 0.4, feather: 0.6 });
                }
                Ok(())
            })),
        )
        .expect("register dynamic topology test definition");
        EffectNode::new(effect_type)
    }

    #[test]
    fn environment_map_freezes_each_camera_sample_in_sequence_time() {
        use mondrian_timeline::scene_camera::CameraPose;
        let mut sequence = Sequence::new("Animated environment");
        sequence.settings.frame_rate = Rational::new(30, 1);
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::WHITE,
            TimelineTime::ONE,
            TimelineTime::new(4, 1).unwrap(),
        )
        .unwrap();
        clip.add_effect_node(EffectNode::with_defaults(EffectType::EnvironmentMap));
        clip.add_effect_node(temporal_effect(TimelineTime::new(1, 2).unwrap()));
        sequence.video_tracks[0].add_clip(clip).unwrap();
        sequence
            .scene_camera
            .set_manual_pose(Some(TimelineTime::ONE), CameraPose::default())
            .unwrap();
        sequence
            .scene_camera
            .set_manual_pose(
                Some(TimelineTime::new(2, 1).unwrap()),
                CameraPose { yaw: 90., ..Default::default() },
            )
            .unwrap();
        let fingerprint =
            crate::prepared_visual_program::prepared_visual_author_fingerprint(&sequence).unwrap();
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        sequence.scene_camera = Default::default();
        assert_ne!(
            fingerprint,
            crate::prepared_visual_program::prepared_visual_author_fingerprint(&sequence).unwrap()
        );
        let grid = sequence.time_base();
        let snapshot = |request| {
            let plan = evaluate_prepared_visual_program(&program, request).unwrap();
            let [TimelineRenderPlanElement::SolidColor(solid)] = plan.elements.as_slice() else {
                panic!("expected solid")
            };
            assert!(solid.effect_graph.requires_scene_camera());
            solid.clone()
        };
        let current = snapshot(crate::TimelineEvaluationRequest::export(
            FramePosition::new(60, grid),
        ));
        let previous = snapshot(crate::TimelineEvaluationRequest::preview(
            FramePosition::new(45, grid),
            0.5,
        ));
        assert_ne!(
            current.effect_graph.semantic_fingerprint(),
            previous.effect_graph.semantic_fingerprint()
        );
        let target = mondrian_core::Resolution { width: 16, height: 9 };
        let sampling = program.materialization_contract().image_sampling(target).unwrap();
        let extent = EffectFrameExtent::new(target.width, target.height);
        let request = EffectTemporalExecutionRequest::new(
            66,
            EffectExecutionContinuity::Continuous,
            current.placement.clip_time,
            extent,
            sampling,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(current.frame_seed);
        let mut session = EffectExecutionSession::default();
        for owner in [None, Some(&mut session)] {
            let prepared = program
                .prepare_clip_temporal_program(current.placement, &request, grid, owner)
                .unwrap();
            for solid in [&current, &previous] {
                let graph = prepared.graph_at(solid.placement.clip_time).unwrap();
                assert_eq!(
                    graph.semantic_fingerprint(),
                    solid.effect_graph.semantic_fingerprint()
                );
            }
        }
    }

    #[test]
    fn scene_lighting_freezes_temporal_caustics_per_tap_with_or_without_residency() {
        use mondrian_core::automation::PropertyValue;
        use mondrian_core::{
            ExactAutomationCurve, ExactAutomationKeyframe, Resolution, SceneLightSource,
        };
        use mondrian_effects::{instantiate_effect_node, SceneProjection};
        use mondrian_timeline::scene_light::{SceneLight, SceneLightParameter, SceneLightSample};

        let mut sequence = Sequence::new("Temporal scene lighting");
        sequence.settings.frame_rate = Rational::new(30, 1);
        let half = TimelineTime::new(1, 2).unwrap();
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::WHITE,
            TimelineTime::ONE,
            TimelineTime::new(4, 1).unwrap(),
        )
        .unwrap();
        let mut node = instantiate_effect_node(EffectType::Caustics).unwrap();
        node.set_static_value_by_parameter(
            &EffectType::Caustics.parameter_id("light_type").unwrap(),
            PropertyValue::Enum("first_sequence".into()),
        )
        .unwrap();
        clip.add_effect_node(node);
        clip.add_effect_node(temporal_effect(half));
        sequence.video_tracks[0].add_clip(clip).unwrap();

        let mut key = SceneLight::new(
            "Key",
            SceneLightSample {
                source: SceneLightSource::Point {
                    position: [4., 2., 3.],
                    falloff: mondrian_core::SceneLightFalloff::None,
                },
                ..Default::default()
            },
        );
        let intensity = SceneLightParameter::Intensity;
        let mut curve = ExactAutomationCurve::new(intensity.parameter_id(), 100.0).unwrap();
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(TimelineTime::ONE, 10.))
            .unwrap();
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(
                TimelineTime::new(2, 1).unwrap(),
                90.,
            ))
            .unwrap();
        key.automation.insert(intensity, curve);
        sequence.scene_lights.push(key);
        sequence
            .scene_lights
            .push(SceneLight::new("Ambient", SceneLightSample::default()));
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        let grid = sequence.time_base();
        let snapshot = |frame| {
            let plan = evaluate_prepared_visual_program(
                &program,
                crate::TimelineEvaluationRequest::export(FramePosition::new(frame, grid)),
            )
            .unwrap();
            let [TimelineRenderPlanElement::SolidColor(solid)] = plan.elements.as_slice() else {
                panic!("expected the procedural layer")
            };
            solid.clone()
        };
        let current = snapshot(60);
        let previous = snapshot(45);
        let author = program.materialization_contract().author_resolution();
        let target = Resolution { width: 16, height: 9 };
        let sampling = program.materialization_contract().image_sampling(target).unwrap();
        let expected = |solid: &TimelineSolidColorPlan| {
            assert!(solid.effect_graph.requires_scene_projection());
            let transform = crate::project_affine_to_sampled_extents(
                solid.transform,
                author,
                target,
                author,
                target,
            )
            .unwrap();
            let projection = SceneProjection::from_layer(transform, sampling).unwrap();
            solid
                .effect_graph
                .bind_scene_lighting(None, Some(projection))
                .semantic_fingerprint()
        };
        assert_ne!(expected(&current), expected(&previous));
        let extent = EffectFrameExtent::new(target.width, target.height);
        let request = EffectTemporalExecutionRequest::new(
            66,
            EffectExecutionContinuity::Continuous,
            current.placement.clip_time,
            extent,
            sampling,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .with_output_frame_seed(current.frame_seed);
        let mut session = EffectExecutionSession::default();
        for owner in [None, Some(&mut session)] {
            let prepared = program
                .prepare_clip_temporal_program(current.placement, &request, grid, owner)
                .unwrap();
            for solid in [&current, &previous] {
                let graph = prepared.graph_at(solid.placement.clip_time).unwrap();
                assert_eq!(graph.semantic_fingerprint(), expected(solid));
            }
        }
    }

    #[test]
    fn media_demands_preserve_retime_color_alpha_and_generation() {
        let rate = Rational::new(30, 1);
        let offset = TimelineTime::new(1, 2).expect("offset");
        let mut sequence = Sequence::new("temporal media");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let asset_id = AssetId::new();
        let mut clip = Clip::new(
            asset_id,
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).expect("duration"),
        )
        .expect("Clip");
        clip.set_constant_source_time_map(
            TimelineTime::new(10, 1).expect("origin"),
            TimeScale::new(2, 1).expect("2x"),
        )
        .expect("retime");
        clip.content = ClipContent::Media {
            asset_id,
            interpretation: MediaInterpretation {
                color_space_override: Some(ColorSpace::Rec2100Pq),
                alpha: AlphaInterpretation::Premultiplied,
                ..MediaInterpretation::default()
            },
        };
        clip.add_effect_node(EffectNode::with_defaults(EffectType::BasicCorrection));
        clip.add_effect_node(temporal_effect(offset));
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);
        let program = PreparedVisualProgram::prepare(&sequence).expect("program");
        let evaluation =
            crate::TimelineEvaluationRequest::export(FramePosition::new(30, sequence.time_base()));
        let plan = evaluate_prepared_visual_program(&program, evaluation).expect("plan");
        let extent = EffectFrameExtent::new(4, 2);
        let roi = EffectPixelRoi::new(1, 0, 3, 2);
        let cancellation = ExecutionCancellationToken::new();
        let owner = TimelineFrameExecutionRequest::new(
            evaluation,
            42,
            EffectExecutionContinuity::Discontinuous,
            extent,
            roi,
            cancellation.clone(),
        );
        let batches = collect_timeline_temporal_demands(
            &program,
            &plan,
            42,
            EffectExecutionContinuity::Discontinuous,
            extent,
            roi,
            cancellation,
        )
        .expect("demands");
        assert_eq!(batches.len(), 1);
        let batch = &batches[0];
        assert_eq!(batch.graph().stage_bindings().len(), 2);
        assert_eq!(batch.effect_demands().generation(), 42);
        assert_eq!(batch.execution_request().output_frame_seed(), 30);
        assert_eq!(batch.source_demands().len(), 2);
        let expected = [
            TimelineTime::new(12, 1).expect("current"),
            TimelineTime::new(11, 1).expect("past"),
        ];
        for (demand, expected_time) in batch.source_demands().iter().zip(expected) {
            let TimelineTemporalSource::Media {
                asset_id: demand_asset,
                source_sample,
                color_space_override,
                alpha_interpretation,
                ..
            } = &demand.source
            else {
                panic!("media demand");
            };
            assert_eq!(*demand_asset, asset_id);
            assert_eq!(source_sample.time(), expected_time);
            assert_eq!(*color_space_override, Some(ColorSpace::Rec2100Pq));
            assert_eq!(*alpha_interpretation, AlphaInterpretation::Premultiplied);
        }

        let scope = Arc::new(program).clip_processor_input_plan(batch.placement(), &owner).unwrap();
        let space = mondrian_core::WorkingColorSpace::LinearRec709;
        let samples = [
            [-0.0, 2.0, -0.5, 0.0],
            [0.125, 0.25, 0.5, 0.5],
            [0.25, 0.5, 1.0, 0.75],
            [0.5, 1.0, 2.0, 1.0],
            [1.0, 2.0, 4.0, 1.0],
            [2.0, 4.0, 8.0, 0.75],
            [4.0, 8.0, 16.0, 0.5],
            [8.0, 16.0, 32.0, -0.0],
        ];
        let prepare = |samples: &[[f32; 4]], alpha| {
            scope.prepare_sources(
                batch,
                space,
                &mut |demand, _| {
                    let request = demand.effect_request;
                    Ok(crate::CpuColorFrame::working(
                        mondrian_core::color::WorkingRgbaF32Frame {
                            width: extent.width(),
                            height: extent.height(),
                            color_space: space,
                            sampling: request.sampling(),
                            alpha,
                            data: samples
                                .iter()
                                .copied()
                                .cycle()
                                .take((extent.width() * extent.height()) as usize)
                                .collect(),
                        },
                    ))
                },
                &mut |_| Ok(()),
                &mut mondrian_effects::EffectProcessorControl::uncancelled(),
            )
        };
        let coverage = mondrian_core::ColorFrameAlpha::StraightCoverage;
        for (request, tile) in prepare(&samples, coverage).unwrap().into_frames() {
            let roi = request.input_roi().region();
            let expected = (roi.y()..roi.y() + roi.height()).flat_map(|y| {
                (roi.x()..roi.x() + roi.width())
                    .map(move |x| samples[(y * extent.width() + x) as usize].map(f32::to_bits))
            });
            assert!(tile.pixels().iter().map(|p| p.map(f32::to_bits)).eq(expected));
        }
        for invalid in [[f32::NAN, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.25]] {
            assert!(prepare(&[invalid], coverage).is_err());
        }
        let associated = mondrian_core::ColorFrameAlpha::PremultipliedCoverage;
        for (_, tile) in prepare(&[[0.125, 0.25, 0.5, 0.5]], associated).unwrap().into_frames() {
            assert!(tile.pixels().iter().all(|p| *p == [0.25, 0.5, 1.0, 0.5]));
        }
    }

    #[test]
    fn timewarp_maps_only_the_two_selected_owner_frames_through_a_reverse_clip() {
        use mondrian_core::PropertyValue;

        let mut sequence = Sequence::new("Timewarp over reverse source");
        sequence.settings.frame_rate = Rational::FPS_25;
        let asset_id = AssetId::new();
        let mut clip = Clip::new(asset_id, TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        clip.set_constant_source_time_map(
            TimelineTime::new(10, 1).unwrap(),
            TimeScale::new(-2, 1).unwrap(),
        )
        .unwrap();
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Timewarp).unwrap();
        for (key, value) in [
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("source_frame", PropertyValue::Float(1.25)),
        ] {
            effect
                .set_static_value_by_parameter(
                    &EffectType::Timewarp.parameter_id(key).unwrap(),
                    value,
                )
                .unwrap();
        }
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        let plan = evaluate_prepared_visual_program(
            &program,
            crate::TimelineEvaluationRequest::export(FramePosition::new(8, sequence.time_base())),
        )
        .unwrap();
        let extent = EffectFrameExtent::new(4, 2);
        let batches = collect_timeline_temporal_demands(
            &program,
            &plan,
            42,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .unwrap();
        let [batch] = batches.as_slice() else {
            panic!("expected one authored Timewarp batch");
        };
        assert_eq!(batch.source_demands().len(), 2);
        for (demand, index) in batch.source_demands().iter().zip([1, 2]) {
            assert_eq!(
                demand.effect_request.time(),
                TimelineTime::new(index, 25).unwrap()
            );
            let TimelineTemporalSource::Media { asset_id: source, source_sample, .. } =
                &demand.source
            else {
                panic!("Timewarp must sample this Clip's original media");
            };
            assert_eq!(*source, asset_id);
            assert_eq!(
                *source_sample,
                SourceSampleTarget::strict_predecessor(
                    TimelineTime::new(250 - 2 * index, 25).unwrap()
                ),
            );
        }
        assert_eq!(
            batch.execution().plan_gpu_execution().unwrap().step_count(),
            1
        );
    }

    #[test]
    fn future_media_demand_crosses_the_clip_retime_seam_exactly_once() {
        let rate = Rational::new(30, 1);
        let offset = TimelineTime::new(1, 2).expect("offset");
        let mut sequence = Sequence::new("future temporal media");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let asset_id = AssetId::new();
        let mut clip = Clip::new(
            asset_id,
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).expect("duration"),
        )
        .expect("Clip");
        clip.set_constant_source_time_map(
            TimelineTime::new(10, 1).expect("origin"),
            TimeScale::new(2, 1).expect("2x"),
        )
        .expect("retime");
        clip.add_effect_node(temporal_sample_effect(offset));
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);

        let program = PreparedVisualProgram::prepare(&sequence).expect("program");
        let plan = evaluate_prepared_visual_program(
            &program,
            crate::TimelineEvaluationRequest::export(FramePosition::new(30, sequence.time_base())),
        )
        .expect("plan");
        let extent = EffectFrameExtent::new(4, 2);
        let batches = collect_timeline_temporal_demands(
            &program,
            &plan,
            43,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .expect("future demands");
        let batch = batches.first().expect("one temporal batch");
        assert_eq!(batch.source_demands().len(), 2);
        let source_times = batch
            .source_demands()
            .iter()
            .map(|demand| match demand.source {
                TimelineTemporalSource::Media { source_sample, .. } => source_sample.time(),
                _ => panic!("media demand"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            source_times,
            vec![
                TimelineTime::new(12, 1).expect("current source time"),
                TimelineTime::new(13, 1).expect("future source time"),
            ]
        );
    }

    #[test]
    fn prepared_visual_program_admits_current_time_dag_after_history() {
        let rate = Rational::new(24, 1);
        let offset = TimelineTime::new(1, 2).expect("offset");
        let mut sequence = Sequence::new("temporal DAG");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let asset_id = AssetId::new();
        let mut clip = Clip::new(
            asset_id,
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).expect("duration"),
        )
        .expect("Clip");
        clip.add_effect_node(temporal_dag_effect(offset));
        clip.masks.push(MaskComponent::new(
            "subject".to_owned(),
            MaskEvaluation {
                shape: MaskShape::Rectangle {
                    x: 0.2,
                    y: 0.2,
                    width: 0.6,
                    height: 0.6,
                    corner_radius: 0.1,
                },
                feather: 1.5,
                ..MaskEvaluation::default()
            },
        ));
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);

        let program = PreparedVisualProgram::prepare(&sequence).expect("program");
        let extent = EffectFrameExtent::new(8, 4);
        let mut scratch = crate::TimelineCompositeScratch::default();
        let prepared = scratch
            .prepare_timeline_frame_execution(
                &program,
                TimelineFrameExecutionRequest::new(
                    crate::TimelineEvaluationRequest::export(FramePosition::new(
                        24,
                        sequence.time_base(),
                    )),
                    73,
                    EffectExecutionContinuity::Continuous,
                    extent,
                    extent.full_frame_roi(),
                    ExecutionCancellationToken::new(),
                ),
            )
            .expect("prepared temporal DAG");
        let prepared = prepared
            .bind_temporal_media_image_domains(|_| {
                Ok((
                    extent,
                    program.materialization_contract().image_sampling(
                        mondrian_core::Resolution {
                            width: extent.width(),
                            height: extent.height(),
                        },
                    )?,
                ))
            })
            .expect("bind synthetic source image domain");
        assert_eq!(scratch.effect_execution_diagnostics().generation, Some(73));

        assert_eq!(prepared.batches().len(), 1);
        let batch = &prepared.batches()[0];
        let expected_source_coverage = 2
            * extent.width() as u64
            * extent.height() as u64
            * std::mem::size_of::<[f32; 4]>() as u64;
        assert_eq!(prepared.source_coverage_bytes(), expected_source_coverage);
        assert_eq!(
            batch.effect_demands().coverage_bytes() as u64,
            expected_source_coverage
        );
        assert_eq!(batch.source_demands().len(), 2);
        assert_eq!(batch.graph().graph().nodes.len(), 7);
        assert!(batch.graph().node_use_counts().values().any(|uses| *uses == 2));
        assert!(
            prepared.execution_plan().elements.iter().all(|element| match element {
                TimelineRenderPlanElement::Media(media) =>
                    !graph_requires_temporal(&media.effect_graph),
                _ => true,
            })
        );

        let resolved = batch
            .effect_demands()
            .requests()
            .iter()
            .copied()
            .map(|request| {
                let roi = request.input_roi().region();
                let pixels = (roi.y()..roi.y() + roi.height())
                    .flat_map(|y| {
                        (roi.x()..roi.x() + roi.width()).map(move |x| {
                            [
                                request.time().to_f64() as f32 + x as f32 * 0.01,
                                y as f32 * 0.02,
                                (x + y) as f32 * 0.005,
                                1.0,
                            ]
                        })
                    })
                    .collect::<Vec<_>>();
                let tile = EffectFrameTileF32::new(
                    request.time(),
                    request.frame_extent(),
                    request.sampling(),
                    roi,
                    request.time().numerator(),
                    pixels,
                )
                .expect("source coverage");
                (request, tile)
            })
            .collect::<Vec<_>>();
        let frozen = PreparedTemporalFrameSet::prepare(
            EffectTemporalSourceIdentity::from_complete_semantic_fingerprint([31; 32]),
            batch.effect_demands().clone(),
            resolved,
        )
        .expect("frozen coverage");
        let mut direct_session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(1024 * 1024));
        let mut direct_provider = frozen.clone();
        let direct = execute_prepared_timeline_temporal_batch(
            &mut direct_session,
            batch,
            &mut direct_provider,
        )
        .expect("direct production execution");
        assert_eq!(direct.execution_tiles(), 1);

        let output_bytes =
            extent.width() as usize * extent.height() as usize * std::mem::size_of::<[f32; 4]>();
        let tiled_budget = batch.effect_demands().coverage_bytes() + output_bytes + 512;
        let mut tiled_session =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(tiled_budget));
        let mut tiled_provider = frozen;
        let tiled = execute_prepared_timeline_temporal_batch(
            &mut tiled_session,
            batch,
            &mut tiled_provider,
        )
        .expect("tiled production execution");
        assert!(tiled.execution_tiles() > 1);
        assert!(tiled.peak_working_bytes() <= tiled_budget);
        assert_eq!(tiled.tile().pixels(), direct.tile().pixels());
    }

    #[test]
    fn frame_preparation_shares_topology_owner_across_current_and_sampled_graphs() {
        let rate = Rational::new(24, 1);
        let offset = TimelineTime::new(1, 2).expect("offset");
        let mut sequence = Sequence::new("owner-scoped temporal topology");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(5, 1).expect("duration"),
        )
        .expect("Clip");
        clip.add_effect_node(sampled_dynamic_topology_effect());
        clip.add_effect_node(temporal_effect(offset));
        track.add_clip(clip).expect("add Clip");
        sequence.video_tracks.push(track);

        let program = PreparedVisualProgram::prepare(&sequence).expect("program");
        let extent = EffectFrameExtent::new(8, 4);
        let request = TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest::export(FramePosition::new(24, sequence.time_base())),
            91,
            EffectExecutionContinuity::Continuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let mut scratch = crate::TimelineCompositeScratch::default();

        let prepared = scratch
            .prepare_timeline_frame_execution(&program, request.clone())
            .expect("prepare temporal topology frame");
        let prepared = prepared
            .bind_temporal_media_image_domains(|_| {
                Ok((
                    extent,
                    program.materialization_contract().image_sampling(
                        mondrian_core::Resolution {
                            width: extent.width(),
                            height: extent.height(),
                        },
                    )?,
                ))
            })
            .expect("bind synthetic source image domain");
        assert_eq!(prepared.batches().len(), 1);
        assert_eq!(
            scratch.effect_execution_diagnostics().topology_entries,
            2,
            "ordinary root and sampled topology variants must reside in one owner Session"
        );

        let repeated = scratch
            .prepare_timeline_frame_execution(&program, request)
            .expect("reuse temporal topology frame");
        repeated
            .bind_temporal_media_image_domains(|_| {
                Ok((
                    extent,
                    program.materialization_contract().image_sampling(
                        mondrian_core::Resolution {
                            width: extent.width(),
                            height: extent.height(),
                        },
                    )?,
                ))
            })
            .expect("reuse source-domain preparation in the original Session");
        assert_eq!(
            scratch.effect_execution_diagnostics().topology_entries,
            2,
            "repeated same-generation preparation must reuse both variants"
        );
    }

    #[test]
    fn nested_transition_demands_keep_exact_endpoint_side() {
        let rate = Rational::new(30, 1);
        let offset = TimelineTime::new(1, 30).expect("offset");
        let child_id = SequenceId::new();
        let mut sequence = Sequence::new("temporal nested transition");
        sequence.settings.frame_rate = rate;
        sequence.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let mut left = Clip::new_nested_sequence(
            child_id,
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
            None,
        )
        .expect("left");
        left.add_effect_node(temporal_effect(offset));
        let left_id = left.id;
        let mut right = Clip::new_nested_sequence(
            child_id,
            TimelineTime::new(1, 1).expect("position"),
            TimelineTime::new(1, 1).expect("duration"),
            None,
        )
        .expect("right");
        right.add_effect_node(temporal_effect(offset));
        let right_id = right.id;
        track.add_clip(left).expect("left");
        track.add_clip(right).expect("right");
        sequence.video_tracks.push(track);
        let transition = mondrian_timeline::VideoTransition::cross_dissolve(
            left_id,
            right_id,
            mondrian_core::TimelineTimeRange::new(
                TimelineTime::new(29, 30).expect("start"),
                TimelineTime::new(2, 30).expect("duration"),
            )
            .expect("range"),
        );
        let transition_id = transition.id;
        sequence.video_transitions.push(transition);
        let program = PreparedVisualProgram::prepare(&sequence).expect("program");
        let plan = evaluate_prepared_visual_program(
            &program,
            crate::TimelineEvaluationRequest::export(FramePosition::new(30, sequence.time_base())),
        )
        .expect("plan");
        let extent = EffectFrameExtent::new(2, 2);
        let batches = collect_timeline_temporal_demands(
            &program,
            &plan,
            7,
            EffectExecutionContinuity::Continuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        )
        .expect("demands");
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches[0].placement().endpoint,
            mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionLeft {
                transition_id
            }
        );
        assert_eq!(
            batches[1].placement().endpoint,
            mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionRight {
                transition_id
            }
        );
        assert!(
            batches.iter().all(|batch| batch.source_demands().iter().all(|demand| matches!(
                &demand.source,
                TimelineTemporalSource::NestedSequence {
                    sequence_id,
                    color_processing: NestedColorProcessing::PreserveChildWorkingSpace,
                    ..
                } if *sequence_id == child_id
            )))
        );
    }
    #[test]
    fn original_frame_request_survives_backend_lowering_and_evaluation() {
        use std::time::{Duration, Instant};
        let sequence = Sequence::new("original frame authority");
        let program = PreparedVisualProgram::prepare(&sequence).unwrap();
        let extent = EffectFrameExtent::new(12, 8);
        let deadline = Instant::now() + Duration::from_secs(30);
        let cancellation = ExecutionCancellationToken::new().with_deadline(deadline);
        let owner = TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest::export(FramePosition::new(1, sequence.time_base())),
            601,
            EffectExecutionContinuity::Continuous,
            extent,
            extent.full_frame_roi(),
            cancellation.clone(),
        );
        let mut scratch = crate::TimelineCompositeScratch::default();
        let prepared = scratch.prepare_timeline_frame_execution(&program, owner.clone()).unwrap();
        assert_eq!(prepared.request().evaluation(), owner.evaluation());
        assert_eq!(prepared.request().generation(), 601);
        assert_eq!(
            prepared.request().continuity(),
            EffectExecutionContinuity::Continuous
        );
        assert_eq!(prepared.request().frame_extent(), extent);
        assert_eq!(prepared.request().output_roi(), extent.full_frame_roi());
        assert_eq!(prepared.request().cancellation().deadline(), Some(deadline));
        let mut foreign = prepared.execution_plan().clone();
        foreign.position.frame += 1;
        assert!(prepared.clone().try_with_execution_plan(foreign).is_err());
        let mut foreign = prepared.execution_plan().clone();
        foreign.intent = crate::TimelineRenderIntent::Preview;
        assert!(prepared.clone().try_with_execution_plan(foreign).is_err());
        let plan = prepared.execution_plan().clone();
        let lowered = prepared.try_with_execution_plan(plan).unwrap();
        let evaluation = crate::PreparedVisualFrameEvaluation::new(lowered, ());
        cancellation.cancel();
        assert!(evaluation.execution_request().cancellation().is_canceled());
        assert_eq!(evaluation.execution_request().generation(), 601);
        assert_eq!(
            evaluation.execution_request().cancellation().deadline(),
            Some(deadline)
        );
    }

    fn title_test_font_family() -> &'static str {
        static FAMILY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        FAMILY
            .get_or_init(|| {
                // These ASCII fixtures exercise image ownership and geometry, not
                // the product's default font or CJK installation requirements.
                let fonts = cosmic_text::FontSystem::new();
                for family in ["Arial", "DejaVu Sans", "Liberation Sans", "Helvetica"] {
                    if fonts
                        .db()
                        .query(&cosmic_text::fontdb::Query {
                            families: &[cosmic_text::fontdb::Family::Name(family)],
                            ..Default::default()
                        })
                        .is_some()
                    {
                        return family.to_owned();
                    }
                }
                panic!("temporal title fixtures require an installed Latin outline font");
            })
            .as_str()
    }

    fn prepared_title_history(
        extent: EffectFrameExtent,
    ) -> (
        Arc<PreparedVisualProgram>,
        TimelineFrameExecutionRequest,
        PreparedTimelineFrameExecution,
    ) {
        use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
        use mondrian_core::{BasicTitle, Keyframe};
        let mut sequence = Sequence::new("Original title history domain");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.color.working_color_space =
            mondrian_core::WorkingColorSpace::LinearRec709;
        sequence.settings.resolution = mondrian_core::Resolution { width: 317, height: 179 };
        sequence.video_tracks.clear();
        let mut clip = Clip::new_basic_title(
            "Off-canvas history ".repeat(3),
            title_test_font_family(),
            TimelineTime::new(5, 1).unwrap(),
            TimelineTime::new(3, 1).unwrap(),
        )
        .unwrap();
        for (time, size) in [
            (TimelineTime::ZERO, 20.0),
            (TimelineTime::new(2, 1).unwrap(), 44.0),
        ] {
            clip.apply_property_mutation(PropertyMutation::SetKeyframe {
                path: BasicTitle::FONT_SIZE_PATH.into(),
                keyframe: Keyframe::linear(time, PropertyValue::Float(size)),
            })
            .unwrap();
        }
        clip.apply_property_mutation(PropertyMutation::SetStaticValue {
            path: BasicTitle::FILL_PATH.into(),
            value: PropertyValue::Color(Color { r: 2.0, g: -0.25, b: 1.5, a: 0.6 }),
        })
        .unwrap();
        clip.add_effect_node(temporal_effect(TimelineTime::new(3, 8).unwrap()));
        let mut track = Track::new_video("Title");
        track.add_clip(clip).unwrap();
        sequence.video_tracks.push(track);
        let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
        let owner = TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest::export(FramePosition::new(24, sequence.time_base())),
            601,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let prepared = crate::TimelineCompositeScratch::default()
            .prepare_timeline_frame_execution(&program, owner.clone())
            .expect("finite title history freezes before actual image binding");
        (program, owner, prepared)
    }

    #[test]
    fn vector_motion_samples_the_geometry_of_each_temporal_title_tap() {
        use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
        let mut sequence = Sequence::new("Vector source history");
        sequence.settings.frame_rate = Rational::new(4, 1);
        sequence.settings.resolution = mondrian_core::Resolution { width: 320, height: 180 };
        let mut clip = Clip::new_basic_title(
            "History",
            title_test_font_family(),
            TimelineTime::new(5, 1).unwrap(),
            TimelineTime::new(3, 1).unwrap(),
        )
        .unwrap();
        let mut motion = EffectNode::with_defaults(EffectType::VectorMotion);
        for (time, scale) in [(TimelineTime::ZERO, 100.), (TimelineTime::ONE, 200.)] {
            motion
                .apply_property_mutation(PropertyMutation::SetKeyframe {
                    path: EffectType::VectorMotion.property_path("scale"),
                    keyframe: Keyframe::linear(time, PropertyValue::Float(scale)),
                })
                .unwrap();
        }
        clip.add_effect_node(motion);
        clip.add_effect_node(temporal_effect(TimelineTime::new(3, 8).unwrap()));
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
        let extent = EffectFrameExtent::new(160, 90);
        let owner = TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest::export(FramePosition::new(24, sequence.time_base())),
            602,
            EffectExecutionContinuity::Discontinuous,
            extent,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        let prepared = crate::TimelineCompositeScratch::default()
            .prepare_timeline_frame_execution(&program, owner)
            .unwrap();
        let [input] = prepared.temporal_title_inputs() else {
            panic!("expected one title history")
        };
        assert_eq!(input.title().title.vector_transform.coefficients()[0], 2.);
        let (_, past) = input
            .source_samples()
            .find(|(time, _)| *time == TimelineTime::new(5, 8).unwrap())
            .expect("clip-local subframe tap");
        assert_eq!(
            past.vector_transform.coefficients(),
            [1.625, 0., -100., 0., 1.625, -56.25]
        );
    }

    #[test]
    fn title_processor_scope_keeps_actual_uniform_density_on_rounded_proxy_canvas() {
        let resolution = mondrian_core::Resolution { width: 159, height: 90 };
        let (program, owner, prepared) =
            prepared_title_history(EffectFrameExtent::new(resolution.width, resolution.height));
        let input = &prepared.temporal_title_inputs()[0];
        let title = input.source_samples().next().unwrap().1;
        let contract = program.materialization_contract();
        let mut rasterizer = crate::BasicTitleRasterizer::new();
        let raster = rasterizer
            .rasterize(
                title,
                contract.author_resolution(),
                contract.title_safe_margin(),
                resolution,
                mondrian_core::WorkingColorSpace::LinearRec709,
                contract.sample_aspect_ratio(),
            )
            .unwrap();
        assert_ne!(
            raster.metadata().sampling(),
            contract.image_sampling(resolution).unwrap(),
            "rounded canvas axes differ; title shaping still uses its actual uniform density"
        );
        let plan = program.clip_processor_input_plan(input.title().placement, &owner).unwrap();
        let bound = plan.clone().with_title_raster(&raster, resolution).unwrap();
        let domain = bound.title_image_domain().unwrap();
        assert_eq!(domain.image().sampling(), raster.metadata().sampling());
        assert_eq!(domain.image().origin(), raster.sampled_origin());
        assert!(bound.shares_source_origin(&plan));
        assert!(
            !bound.matches_semantics(&plan),
            "a different value plane cannot borrow current pixels"
        );
        let foreign = rasterizer
            .rasterize(
                title,
                contract.author_resolution(),
                contract.title_safe_margin(),
                mondrian_core::Resolution { width: resolution.width + 1, ..resolution },
                mondrian_core::WorkingColorSpace::LinearRec709,
                contract.sample_aspect_ratio(),
            )
            .unwrap();
        assert!(plan.with_title_raster(&foreign, resolution).is_err());
    }

    #[test]
    fn title_history_freezes_before_producer_image_domain_binding() {
        let (_, _, prepared) = prepared_title_history(EffectFrameExtent::new(16_384, 8_192));
        assert!(prepared.has_unbound_temporal_sources());
        assert!(prepared.batches().is_empty());
        assert_eq!(prepared.source_coverage_bytes(), 0);
        assert_eq!(
            prepared.temporal_title_inputs()[0]
                .source_samples()
                .map(|(time, title)| (time, title.font_size))
                .collect::<Vec<_>>(),
            [
                (TimelineTime::ONE, 32.0),
                (TimelineTime::new(5, 8).unwrap(), 27.5)
            ],
            "original Clip author time is independent of Sequence time and its evaluation grid"
        );
        assert!(
            prepared.try_into_parts().is_err(),
            "unbound title images cannot enter DSP"
        );
    }

    #[test]
    fn title_history_union_executes_original_rasters_without_canvas_clipping() {
        let space = mondrian_core::WorkingColorSpace::LinearRec709;
        let (program, owner, prepared) = prepared_title_history(EffectFrameExtent::new(317, 179));
        let input = &prepared.temporal_title_inputs()[0];
        let materialization = input.materialization_contract();
        let mut rasterizer = crate::BasicTitleRasterizer::new();
        let rasters = input
            .source_samples()
            .map(|(_, title)| {
                rasterizer
                    .rasterize(
                        title,
                        materialization.author_resolution(),
                        materialization.title_safe_margin(),
                        input.producer_resolution(),
                        space,
                        materialization.sample_aspect_ratio(),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut wrong = rasters.clone();
        wrong.swap(0, 1);
        assert!(
            prepared.bind_temporal_title_images(space, |_| Ok(wrong.clone())).is_err(),
            "another history instant cannot substitute for the requested title"
        );
        assert!(
            prepared.has_unbound_temporal_sources(),
            "failed binding is transactional"
        );
        let bound = prepared.bind_temporal_title_images(space, |_| Ok(rasters.clone())).unwrap();
        assert!(!bound.has_unbound_temporal_sources());
        assert_eq!(bound.request().evaluation(), owner.evaluation());
        let batch = &bound.batches()[0];
        let domain = batch.title_image_domain().unwrap().image();
        assert!(
            rasters.iter().any(|raster| {
                raster.sampled_origin().iter().any(|origin| *origin < 0)
                    || i64::from(raster.sampled_origin()[0])
                        + i64::from(raster.frame().descriptor().width)
                        > i64::from(materialization.author_resolution().width)
                    || i64::from(raster.sampled_origin()[1])
                        + i64::from(raster.frame().descriptor().height)
                        > i64::from(materialization.author_resolution().height)
            }),
            "this workload includes actual ink outside the author canvas"
        );
        let scope = program.clip_processor_input_plan(batch.placement(), &owner).unwrap();
        let mut control = mondrian_effects::EffectProcessorControl::uncancelled();
        let mut frames = scope
            .prepare_sources(
                batch,
                space,
                &mut |demand, _| {
                    let index = batch
                        .source_demands()
                        .iter()
                        .position(|d| d.effect_request == demand.effect_request)
                        .unwrap();
                    domain
                        .materialize(
                            &rasters[index],
                            |_| Ok::<_, crate::BasicTitleRasterError>(()),
                            || Ok(()),
                        )
                        .map_err(|error| {
                            mondrian_effects::EffectExecutionError::InputUnavailable {
                                reason: error.to_string(),
                            }
                            .into()
                        })
                },
                &mut |_| Ok(()),
                &mut control,
            )
            .unwrap();
        let partial = TimelineTemporalDemandBatch {
            role: TemporalBatchRole::ProcessorInput,
            ..batch.clone()
        };
        let rejected = crate::TimelineCompositeInputSource::temporal(
            &partial,
            frames.clone(),
            Arc::new(scope.clone()),
            Sequence::new("Rejected partial work")
                .settings
                .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
                .unwrap(),
            input.producer_resolution(),
            domain.sampled_source_to_author(),
            &mut |_| panic!("partial work must fail before source admission"),
        );
        assert!(
            rejected.is_err(),
            "upstream inputs cannot stand in for complete Clip output"
        );
        let mut bank =
            EffectExecutionSession::new(EffectExecutionSessionConfig::uncached(64 * 1024 * 1024));
        let output = execute_prepared_timeline_temporal_batch_with_control(
            &mut bank,
            batch,
            &mut frames,
            &mut control,
        )
        .unwrap();
        assert_eq!(output.tile().frame_extent(), domain.extent());
        let sample = |raster: &crate::BasicTitleRasterFrame, x: i64, y: i64| {
            let source = raster.frame().rgba_f32();
            let x = x - i64::from(raster.sampled_origin()[0]);
            let y = y - i64::from(raster.sampled_origin()[1]);
            if x < 0 || y < 0 || x >= i64::from(source.width) || y >= i64::from(source.height) {
                [0.0; 4]
            } else {
                source.data[y as usize * source.width as usize + x as usize]
            }
        };
        for (index, actual) in output.tile().pixels().iter().enumerate() {
            let x =
                i64::from(domain.origin()[0]) + (index % domain.extent().width() as usize) as i64;
            let y =
                i64::from(domain.origin()[1]) + (index / domain.extent().width() as usize) as i64;
            let current = sample(&rasters[0], x, y).map(f64::from);
            let past = sample(&rasters[1], x, y).map(f64::from);
            let alpha = current[3] * 0.75 + past[3] * 0.25;
            let mut expected = [0.0; 4];
            if alpha > 0.0 {
                for channel in 0..3 {
                    expected[channel] = (current[channel] * current[3] * 0.75
                        + past[channel] * past[3] * 0.25)
                        / alpha;
                }
                expected[3] = alpha;
            }
            for channel in 0..4 {
                assert!(
                    (f64::from(actual[channel]) - expected[channel]).abs() < 2e-6,
                    "source-plane pixel {index} channel {channel}: {} vs {}",
                    actual[channel],
                    expected[channel]
                );
            }
        }
    }

    #[test]
    fn temporal_title_batches_retain_original_mixed_layer_order() {
        use mondrian_core::automation::{PropertyHost, PropertyMutation, PropertyValue};
        for title_first in [false, true] {
            let mut sequence = Sequence::new("Original mixed temporal order");
            sequence.settings.frame_rate = Rational::new(4, 1);
            sequence.settings.resolution = mondrian_core::Resolution { width: 317, height: 179 };
            sequence.video_tracks.clear();
            let mut title = Clip::new_basic_title(
                "Original order",
                title_test_font_family(),
                TimelineTime::ZERO,
                TimelineTime::new(3, 1).unwrap(),
            )
            .unwrap();
            title
                .apply_property_mutation(PropertyMutation::SetStaticValue {
                    path: mondrian_core::BasicTitle::FILL_PATH.into(),
                    value: PropertyValue::Color(mondrian_core::Color {
                        r: 1.,
                        g: 0.25,
                        b: 0.5,
                        a: 0.75,
                    }),
                })
                .unwrap();
            let mut solid = Clip::new_solid_color(
                AssetId::new(),
                mondrian_core::Color { r: 0.25, g: 0.5, b: 1., a: 1. },
                TimelineTime::ZERO,
                TimelineTime::new(3, 1).unwrap(),
            )
            .unwrap();
            for clip in [&mut title, &mut solid] {
                clip.add_effect_node(temporal_effect(TimelineTime::new(3, 8).unwrap()));
            }
            let clips = if title_first {
                [title, solid]
            } else {
                [solid, title]
            };
            let expected = clips.iter().map(|clip| clip.id).collect::<Vec<_>>();
            for clip in clips {
                let mut track = Track::new_video("Original layer");
                track.add_clip(clip).unwrap();
                sequence.video_tracks.push(track);
            }
            let program = PreparedVisualProgram::prepare(&sequence).unwrap();
            let extent = EffectFrameExtent::new(317, 179);
            let owner = TimelineFrameExecutionRequest::new(
                crate::TimelineEvaluationRequest::export(FramePosition::new(
                    4,
                    sequence.time_base(),
                )),
                602,
                EffectExecutionContinuity::Discontinuous,
                extent,
                extent.full_frame_roi(),
                ExecutionCancellationToken::new(),
            );
            let frame = crate::TimelineCompositeScratch::default()
                .prepare_timeline_frame_execution(&program, owner)
                .unwrap();
            let mut rasterizer = crate::BasicTitleRasterizer::new();
            let space = mondrian_core::WorkingColorSpace::LinearRec709;
            let bound = frame
                .bind_temporal_title_images(space, |input| {
                    let m = input.materialization_contract();
                    input
                        .source_samples()
                        .map(|(_, title)| {
                            rasterizer
                                .rasterize(
                                    title,
                                    m.author_resolution(),
                                    m.title_safe_margin(),
                                    input.producer_resolution(),
                                    space,
                                    m.sample_aspect_ratio(),
                                )
                                .map_err(|e| TimelineTemporalPreparationError::SourceSampling {
                                    clip_id: input.title().placement.clip_id,
                                    reason: e.to_string(),
                                })
                        })
                        .collect()
                })
                .unwrap();
            assert_eq!(
                bound
                    .batches()
                    .iter()
                    .map(|batch| batch.placement().clip_id)
                    .collect::<Vec<_>>(),
                expected,
                "late title image binding must retain original render order"
            );
        }
    }

    #[test]
    fn media_image_domain_binding_precedes_demand_expansion_and_preserves_authority() {
        let mut sequence = Sequence::new("Media input domain");
        sequence.settings.frame_rate = Rational::new(24, 1);
        let mut clip = Clip::new(
            AssetId::new(),
            TimelineTime::ZERO,
            TimelineTime::new(4, 1).unwrap(),
        )
        .unwrap();
        clip.add_effect_node(temporal_effect(TimelineTime::new(1, 2).unwrap()));
        sequence.video_tracks[0].add_clip(clip).unwrap();
        let program = Arc::new(PreparedVisualProgram::prepare(&sequence).unwrap());
        // This canvas must not become a multi-GiB provisional Media dependency.
        let output_extent = EffectFrameExtent::new(16_384, 8_192);
        let source_extent = EffectFrameExtent::new(3, 5);
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [Rational::new(1, 2), Rational::new(3, 4)],
        )
        .unwrap();
        let cancellation = ExecutionCancellationToken::new();
        let owner = TimelineFrameExecutionRequest::new(
            crate::TimelineEvaluationRequest::export(FramePosition::new(24, sequence.time_base())),
            601,
            EffectExecutionContinuity::Continuous,
            output_extent,
            output_extent.full_frame_roi(),
            cancellation.clone(),
        );
        let mut scratch = crate::TimelineCompositeScratch::default();
        let prepared = scratch.prepare_timeline_frame_execution(&program, owner.clone()).unwrap();
        assert!(prepared.has_unbound_temporal_media());
        assert!(prepared.batches().is_empty());
        assert_eq!(prepared.source_coverage_bytes(), 0);
        assert_eq!(
            prepared.temporal_media_inputs()[0]
                .source_samples()
                .map(|(time, _)| time)
                .collect::<Vec<_>>(),
            vec![
                TimelineTime::new(1, 1).unwrap(),
                TimelineTime::new(1, 2).unwrap()
            ],
            "all exact source instants are schedulable before image-domain binding",
        );
        assert!(prepared.clone().try_into_parts().is_err());
        assert!(prepared
            .bind_temporal_media_image_domains(|_| { Ok((EffectFrameExtent::new(0, 5), sampling)) })
            .is_err());
        assert!(
            prepared.has_unbound_temporal_media(),
            "failed binding is transactional"
        );

        struct NoDsp;
        impl crate::PreparedVisualExecutionAdapter<()> for NoDsp {
            type Output = ();
            type Error = String;
            fn materialize_node(
                &mut self,
                _: crate::PreparedVisualExecutionNodeInputs<'_, (), ()>,
            ) -> Result<(), String> {
                panic!("unbound image domains must stop the entire closure before DSP");
            }
        }
        let color = sequence.settings.root_program_color_context(&Default::default()).unwrap();
        let mut closure = crate::prepare_visual_frame_closure(
            crate::PreparedVisualFrameClosureRequest {
                root_sequence: &sequence,
                sequences: &[],
                root_position: owner.evaluation().position,
                root_resolution: mondrian_core::Resolution {
                    width: output_extent.width(),
                    height: output_extent.height(),
                },
                root_color_context: color,
                child_canvas_policy: crate::PreparedVisualChildCanvasPolicy::Authored,
            },
            |_| Ok(Arc::clone(&program)),
            |_, _, _, _, _| {
                Ok(crate::PreparedVisualFrameEvaluation::new(
                    prepared.clone(),
                    (),
                ))
            },
        )
        .unwrap();
        assert!(matches!(
            crate::execute_prepared_visual_closure(&closure, &mut NoDsp),
            Err(crate::PreparedVisualExecutionError::Structure(
                crate::PreparedVisualExecutionStructureError::UnboundTemporalSource { .. }
            ))
        ));
        closure
            .bind_temporal_media_image_domains(|_, _| Ok((source_extent, sampling)))
            .unwrap();
        assert_eq!(
            closure.conservative_cpu_nested_materialization_active_bytes().unwrap(),
            (2 + 1 + 4) * 3 * 5 * 16,
            "GPU-deferred root still charges actual temporal source tiles, output and local work"
        );

        let bound = prepared
            .bind_temporal_media_image_domains(|_| Ok((source_extent, sampling)))
            .unwrap();
        assert!(!bound.has_unbound_temporal_media());
        assert_eq!(bound.request().evaluation(), owner.evaluation());
        assert_eq!(bound.request().frame_extent(), output_extent);
        assert_eq!(bound.source_coverage_bytes(), 2 * 3 * 5 * 16);
        let batch = &bound.batches()[0];
        assert_eq!(batch.execution_request().frame_extent(), source_extent);
        assert_eq!(batch.execution_request().sampling(), sampling);
        let wrong_seed = batch
            .execution_request()
            .clone()
            .with_output_frame_seed(batch.execution_request().output_frame_seed() + 1);
        assert!(
            prepared.temporal_media_inputs()[0]
                .input
                .program
                .bind_image_domain(&wrong_seed)
                .is_err(),
            "binding cannot silently reevaluate another time-expanded program"
        );
        assert_eq!(
            batch.execution_request().output_roi(),
            source_extent.full_frame_roi()
        );
        assert_eq!(batch.execution_request().generation(), 601);
        assert_eq!(
            batch.execution_request().continuity(),
            EffectExecutionContinuity::Continuous
        );
        assert_eq!(
            batch.execution_request().output_frame_seed(),
            bound.temporal_media_inputs()[0].media().frame_seed
        );
        assert_eq!(
            batch.execution_request().output_time(),
            batch.placement().clip_time
        );
        bound
            .bind_temporal_media_image_domains(|_| {
                panic!("a resumed wait must reuse its bound domain")
            })
            .unwrap();
        cancellation.cancel();
        assert!(batch.execution_request().cancellation().is_canceled());
        assert!(bound.request().cancellation().is_canceled());
    }
}

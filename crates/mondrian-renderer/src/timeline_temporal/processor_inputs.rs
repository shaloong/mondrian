//! One dispatched job's source owner across Clip and named Transition calls.

use super::*;
use mondrian_effects::{
    CompiledEffectStageBinding, EffectProcessorControl, EffectProcessorInputImage,
    EffectProcessorInputRequest, EffectProcessorInputService, EffectProcessorNamedInputBinding,
    EffectProcessorSharedInput, PreparedEffectProcessorInput,
};

/// The original producer owned by one actual Preview/Export job. Callbacks
/// freeze source data only. The restored original bank executes returned work;
/// no callback may run DSP while this mutable producer loan is outstanding.
pub trait TimelineProcessorSources {
    /// Attest a recursive Clip scope before binding another frozen Program/frame
    /// to this job's existing source service. Even source-free prefixes require
    /// this proof; they must not bypass validation by avoiding raw source I/O.
    fn validate_clip_scope(
        &mut self,
        _plan: &PreparedTimelineClipInputPlan,
        _working_space: mondrian_core::WorkingColorSpace,
    ) -> Result<(), EffectTemporalExecutionError> {
        Err(unavailable(
            "source owner cannot attest a recursive Clip scope",
        ))
    }

    /// Freeze an original raw Clip producer whose pixels need the restored bank
    /// (for example a child Sequence). None retains the ready-frame resolver.
    /// The result declares full producer geometry/format at the requested Clip
    /// value time; any physical child clock stays inside its prepared work.
    #[allow(clippy::too_many_arguments)]
    fn prepare_clip_source(
        &mut self,
        _plan: &PreparedTimelineClipInputPlan,
        _batch: &TimelineTemporalDemandBatch,
        _authority: &TimelineFrameExecutionAuthority,
        _working_space: mondrian_core::WorkingColorSpace,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<PreparedEffectProcessorInput>, EffectTemporalExecutionError> {
        Ok(None)
    }

    /// Attest an existing current raster using the same scope checks as
    /// `resolve_clip`. Owners that may substitute pixels leave this disabled.
    fn attest_current_clip_raster(
        &self,
        _plan: &PreparedTimelineClipInputPlan,
        _working_space: mondrian_core::WorkingColorSpace,
    ) -> Result<bool, EffectTemporalExecutionError> {
        Ok(false)
    }

    /// Freeze the original named picture producer. Temporal pictures bind the
    /// complete time program to the actual raster. A layout request does not
    /// retain temporal pixel coverage. DSP runs after the source loan returns.
    #[allow(clippy::too_many_arguments)]
    fn prepare_picture_source(
        &mut self,
        _plan: &Arc<PreparedTimelineClipInputPlan>,
        _element: &crate::TimelineRenderPlanElement,
        _read_pixels: bool,
        _authority: &TimelineFrameExecutionAuthority,
        _deadline: std::time::Instant,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<TimelinePictureSource, EffectTemporalExecutionError> {
        Err(unavailable("source owner has no named picture producer"))
    }

    /// Freeze a historical canvas through this job's original source producers.
    #[allow(clippy::too_many_arguments)]
    fn prepare_adjustment_backdrop(
        &mut self,
        _plan: &Arc<PreparedTimelineClipInputPlan>,
        _image: EffectProcessorInputImage,
        _authority: &TimelineFrameExecutionAuthority,
        _deadline: std::time::Instant,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Err(unavailable(
            "source owner has no historical Adjustment backdrop recipe",
        ))
    }

    /// Query the original title producer without acquiring working pixels.
    /// The frozen Program supplies the exact value and the scope supplies its
    /// original shaping canvas; this does not execute an Effect prefix.
    #[allow(clippy::too_many_arguments)]
    fn title_metadata(
        &mut self,
        _plan: &PreparedTimelineClipInputPlan,
        _title: &mondrian_core::EvaluatedBasicTitle,
        _producer_resolution: mondrian_core::Resolution,
        _working_space: mondrian_core::WorkingColorSpace,
        _deadline: std::time::Instant,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        Err(unavailable("source owner has no title geometry producer"))
    }

    fn resolve_clip(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&crate::CpuColorFrame>,
        working_space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>;

    #[allow(clippy::too_many_arguments)]
    fn prepare_transition_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        authority: &TimelineFrameExecutionAuthority,
        working_space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError>;

    /// Prepare the original common lower stack at the requested Sequence time.
    /// Called only on a shared-value miss; it freezes source values without DSP.
    #[allow(clippy::too_many_arguments)]
    fn prepare_transition_backdrop(
        &mut self,
        _binding: &EffectProcessorNamedInputBinding,
        _request: EffectProcessorInputRequest,
        _authority: &TimelineFrameExecutionAuthority,
        _working_space: mondrian_core::WorkingColorSpace,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Err(unavailable(
            "producer has no historical Transition backdrop recipe",
        ))
    }
}

type TimelineProcessorSourceResolver<'a> = dyn FnMut(
        &PreparedTimelineClipInputPlan,
        &TimelineTemporalDemandBatch,
        Option<&crate::CpuColorFrame>,
        mondrian_core::WorkingColorSpace,
        &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>
    + 'a;

enum SourceResolver<'a> {
    ClipOnly(&'a mut TimelineProcessorSourceResolver<'a>),
    Shared(&'a mut dyn TimelineProcessorSources),
}

/// The same source-service loan supplies pixels and, when implemented by its
/// original title producer, geometry. Legacy pixel closures remain valid.
pub(super) trait ClipSourceResolver {
    fn prepare_adjustment_backdrop(
        &mut self,
        _plan: &Arc<PreparedTimelineClipInputPlan>,
        _image: EffectProcessorInputImage,
        _deadline: std::time::Instant,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Err(unavailable(
            "source resolver has no historical Adjustment backdrop recipe",
        ))
    }

    fn prepare_transition_input_plan(
        &mut self,
        _address: super::clip_inputs::Address<'_>,
        _request: EffectProcessorInputRequest,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        Err(unavailable(
            "source resolver has no ordered Transition producer",
        ))
    }

    fn prepare_picture_source(
        &mut self,
        _plan: &Arc<PreparedTimelineClipInputPlan>,
        _element: &crate::TimelineRenderPlanElement,
        _read_pixels: bool,
        _deadline: std::time::Instant,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<
        (TimelinePictureSource, mondrian_core::WorkingColorSpace),
        EffectTemporalExecutionError,
    > {
        Err(unavailable("source resolver has no named picture producer"))
    }

    fn prepare_rebound_input(
        &mut self,
        _scope: &PreparedTimelineClipInputPlan,
        _address: super::clip_inputs::Address<'_>,
        _request: EffectProcessorInputRequest,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        Err(unavailable(
            "source scope belongs to another frozen program or frame",
        ))
    }

    fn prepare_source(
        &mut self,
        _scope: Option<&PreparedTimelineClipInputPlan>,
        _batch: &TimelineTemporalDemandBatch,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<PreparedEffectProcessorInput>, EffectTemporalExecutionError> {
        Ok(None)
    }

    fn current_source_raster(
        &self,
        _scope: Option<&PreparedTimelineClipInputPlan>,
        _time: TimelineTime,
    ) -> Option<(EffectFrameExtent, mondrian_core::ImageSampling)> {
        None
    }

    fn retain_current_source(
        &self,
        _scope: Option<&PreparedTimelineClipInputPlan>,
        _batch: &TimelineTemporalDemandBatch,
        _admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<crate::CpuColorFrame>, EffectTemporalExecutionError> {
        Ok(None)
    }

    fn resolve(
        &mut self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>;

    fn title_metadata(
        &mut self,
        _scope: &PreparedTimelineClipInputPlan,
        _title: &mondrian_core::EvaluatedBasicTitle,
        _producer_resolution: mondrian_core::Resolution,
        _deadline: std::time::Instant,
        _control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        Err(unavailable(
            "pixel-only source closure has no title geometry producer",
        ))
    }
}

impl<F> ClipSourceResolver for F
where
    F: FnMut(
        Option<&PreparedTimelineClipInputPlan>,
        &TimelineTemporalDemandBatch,
        &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError>,
{
    fn resolve(
        &mut self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        self(scope, batch, admit, control)
    }
}

struct ScopedClipSources<'borrow, 'job> {
    sources: &'borrow mut SourceResolver<'job>,
    plan: &'borrow PreparedTimelineClipInputPlan,
    current: Option<&'borrow crate::CpuColorFrame>,
    working_space: mondrian_core::WorkingColorSpace,
    authority: &'borrow TimelineFrameExecutionAuthority,
}

impl ClipSourceResolver for ScopedClipSources<'_, '_> {
    fn retain_current_source(
        &self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<crate::CpuColorFrame>, EffectTemporalExecutionError> {
        let selected = scope.unwrap_or(self.plan);
        let (SourceResolver::Shared(sources), Some(frame)) = (&*self.sources, self.current) else {
            return Ok(None);
        };
        if !selected.matches_semantics(self.plan) {
            return Ok(None);
        }
        let [demand] = batch.source_demands() else {
            return Ok(None);
        };
        if batch.role != TemporalBatchRole::RawSourceTransfer
            || !matches!(demand.source, TimelineTemporalSource::Media { .. })
            || demand.effect_request.time() != selected.placement.clip_time
            || demand.source != selected.current_source().map_err(unavailable)?
        {
            return Ok(None);
        }
        check_authority(self.authority)?;
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        selected.validate_source_demands(batch)?;
        if !sources.attest_current_clip_raster(selected, self.working_space)? {
            return Ok(None);
        }
        let payload = frame.rgba_f32();
        let request = demand.effect_request;
        let extent = request.frame_extent();
        if payload.width != extent.width()
            || payload.height != extent.height()
            || payload.sampling != request.sampling()
            || payload.color_space != self.working_space
            || payload.alpha != mondrian_core::ColorFrameAlpha::StraightCoverage
            || request.input_roi().region() != extent.full_frame_roi()
        {
            return Ok(None);
        }
        admit(frame.retained_working_bytes())?;
        mondrian_effects::EffectFloatFrameView::new(
            extent,
            super::clip_inputs::coverage(),
            payload.sampling,
            &payload.data,
        )
        .validate_controlled(&mut || {
            control.check().map_err(|_| EffectTemporalFrameProviderError::Canceled)
        })
        .map_err(|error| match error {
            EffectTemporalFrameProviderError::Canceled => EffectTemporalExecutionError::Canceled,
            other => other.into(),
        })?;
        check_authority(self.authority)?;
        Ok(Some(frame.clone()))
    }

    fn current_source_raster(
        &self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        time: TimelineTime,
    ) -> Option<(EffectFrameExtent, mondrian_core::ImageSampling)> {
        let selected = scope.unwrap_or(self.plan);
        if !selected.matches_semantics(self.plan) || time != selected.placement.clip_time {
            return None;
        }
        let source = self.current?.rgba_f32();
        Some((
            EffectFrameExtent::new(source.width, source.height),
            source.sampling,
        ))
    }

    fn prepare_adjustment_backdrop(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        image: EffectProcessorInputImage,
        deadline: std::time::Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        check_authority(self.authority)?;
        if !plan.shares_frame_origin(self.plan) {
            return Err(unavailable(
                "historical backdrop lost its original source frame",
            ));
        }
        let SourceResolver::Shared(sources) = self.sources else {
            return Err(unavailable(
                "Clip-only source owner cannot bind an Adjustment backdrop",
            ));
        };
        let result = sources.prepare_adjustment_backdrop(
            plan,
            image,
            self.authority,
            deadline,
            admit,
            control,
        );
        check_authority(self.authority)?;
        result
    }

    fn prepare_transition_input_plan(
        &mut self,
        address: super::clip_inputs::Address<'_>,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        let scope = control
            .input_scope::<crate::TimelineTransitionInputScope>()
            .filter(|scope| scope.source_context().is_some())
            .ok_or_else(|| unavailable("ordered Transition has no frozen source context"))?;
        let mut service = TransitionProcessorInputs {
            resolve: self.sources,
            authority: self.authority,
            binding: scope.binding(),
            sequence_time: scope.sequence_time(),
            working_space: scope.working_color_space(),
        };
        match address {
            super::clip_inputs::Address::Named(binding, slot) => {
                service.prepare_named_input_plan(binding, slot, request, admit, control)
            }
            super::clip_inputs::Address::Shared(binding, source) => {
                service.prepare_shared_input_plan(binding, source, request, admit, control)
            }
            super::clip_inputs::Address::Stage(_) => {
                Err(unavailable("Transition requires named inputs"))
            }
        }
    }

    fn prepare_picture_source(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        element: &crate::TimelineRenderPlanElement,
        read_pixels: bool,
        deadline: std::time::Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<
        (TimelinePictureSource, mondrian_core::WorkingColorSpace),
        EffectTemporalExecutionError,
    > {
        check_authority(self.authority)?;
        if !plan.shares_frame_origin(self.plan) {
            return Err(unavailable("named picture lost its original source frame"));
        }
        let SourceResolver::Shared(sources) = self.sources else {
            return Err(unavailable(
                "Clip-only source owner cannot bind a named picture",
            ));
        };
        let space = plan.source_context().map_or(self.working_space, |context| {
            context.color_context().working_color_space()
        });
        let bind = || {
            plan.bind(&TimelineFrameExecutionAuthority::new(
                self.authority.generation(),
                self.authority.continuity(),
                self.authority.cancellation().with_deadline(deadline),
            ))
        };
        let result = if let crate::TimelineRenderPlanElement::SolidColor(solid) = element {
            // The frame-origin check above binds the procedural canvas. The
            // frozen program can fill its temporal demands within this scope.
            let owner = bind();
            let (temporal, request) = FrozenTimelineTemporalInput::prepare(
                plan.program(),
                solid.placement,
                solid.frame_seed,
                &owner,
                owner.evaluation().position.time_base,
                None,
            )
            .map_err(unavailable)?;
            let batch = temporal
                .bind_complete_raster(
                    solid.placement,
                    solid.frame_seed,
                    &owner,
                    (request.frame_extent(), request.sampling()),
                )
                .map_err(unavailable)?;
            let frames = if read_pixels {
                Some(plan.prepare_available_sources(&batch, None, space, admit, control)?)
            } else {
                None
            };
            batch.prepare_named_picture(plan, frames, admit)
        } else if let crate::TimelineRenderPlanElement::BasicTitle(title) = element
            && clip_inputs::needs_time_expansion(&title.effect_graph)
        {
            let owner = bind();
            let temporal =
                PreparedTimelineTemporalTitleInput::prepare(plan.program(), title, &owner)
                    .map_err(unavailable)?
                    .ok_or_else(|| unavailable("title lost its complete temporal program"))?;
            let count = temporal.source_samples().len();
            admit(
                count
                    .checked_mul(std::mem::size_of::<crate::BasicTitleRasterMetadata>())
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )?;
            let mut crops = Vec::with_capacity(count);
            for (_, title) in temporal.source_samples() {
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                crops.push(sources.title_metadata(
                    plan,
                    title,
                    temporal.producer_resolution(),
                    space,
                    deadline,
                    control,
                )?);
            }
            let batch = temporal
                .bind_metadata(&owner, crops.iter().copied(), space)
                .map_err(unavailable)?;
            drop(crops);
            let frames = if read_pixels {
                Some(sources.resolve_clip(plan, &batch, None, space, admit, control)?)
            } else {
                None
            };
            batch.prepare_named_picture(plan, frames, admit)
        } else {
            sources.prepare_picture_source(
                plan,
                element,
                read_pixels,
                self.authority,
                deadline,
                admit,
                control,
            )
        };
        check_authority(self.authority)?;
        result.map(|source| (source, space))
    }

    fn prepare_rebound_input(
        &mut self,
        scope: &PreparedTimelineClipInputPlan,
        address: super::clip_inputs::Address<'_>,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        check_authority(self.authority)?;
        let space = scope.source_context().map_or(self.working_space, |context| {
            context.color_context().working_color_space()
        });
        let SourceResolver::Shared(sources) = self.sources else {
            return Err(unavailable(
                "Clip-only source owner cannot attest another frozen frame",
            ));
        };
        sources.validate_clip_scope(scope, space)?;
        let owner = scope.bind(self.authority);
        let fetch = ScopedClipSources {
            sources: self.sources,
            plan: scope,
            // An enclosing invocation's current pixels cannot represent a child.
            current: None,
            working_space: space,
            authority: self.authority,
        };
        let mut service = scope
            .program
            .clip_processor_inputs_with_scopes(scope.placement, &owner, Some(scope), fetch)
            .map_err(unavailable)?;
        let result = match address {
            super::clip_inputs::Address::Stage(stage) => {
                service.prepare_input_plan(stage, request, admit, control)
            }
            super::clip_inputs::Address::Named(binding, slot) => {
                service.prepare_named_input_plan(binding, slot, request, admit, control)
            }
            super::clip_inputs::Address::Shared(binding, source) => {
                service.prepare_shared_input_plan(binding, source, request, admit, control)
            }
        };
        check_authority(self.authority)?;
        result
    }

    fn prepare_source(
        &mut self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<PreparedEffectProcessorInput>, EffectTemporalExecutionError> {
        check_authority(self.authority)?;
        let selected = scope.unwrap_or(self.plan);
        selected.validate_source_demands(batch)?;
        let result = match self.sources {
            SourceResolver::Shared(sources) => sources.prepare_clip_source(
                selected,
                batch,
                self.authority,
                self.working_space,
                admit,
                control,
            ),
            SourceResolver::ClipOnly(_) => Ok(None),
        };
        check_authority(self.authority)?;
        result
    }

    fn resolve(
        &mut self,
        scope: Option<&PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let selected = scope.unwrap_or(self.plan);
        let current = selected.matches_semantics(self.plan).then_some(self.current).flatten();
        self.sources
            .resolve_clip(selected, batch, current, self.working_space, admit, control)
    }

    fn title_metadata(
        &mut self,
        scope: &PreparedTimelineClipInputPlan,
        title: &mondrian_core::EvaluatedBasicTitle,
        producer_resolution: mondrian_core::Resolution,
        deadline: std::time::Instant,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<crate::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        match self.sources {
            SourceResolver::Shared(sources) => sources.title_metadata(
                scope,
                title,
                producer_resolution,
                self.working_space,
                deadline,
                control,
            ),
            SourceResolver::ClipOnly(_) => Err(unavailable(
                "pixel-only source owner has no title geometry producer",
            )),
        }
    }
}

impl SourceResolver<'_> {
    fn resolve_clip(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&crate::CpuColorFrame>,
        working_space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        match self {
            Self::ClipOnly(resolve) => resolve(plan, batch, current, working_space, admit, control),
            Self::Shared(sources) => {
                sources.resolve_clip(plan, batch, current, working_space, admit, control)
            }
        }
    }
}

pub(super) fn unavailable(reason: impl std::fmt::Display) -> EffectTemporalExecutionError {
    mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.to_string() }.into()
}

/// Freeze the compiler-proven upstream value first, then ask its original
/// producer for the exact crop wave. The caller's current image supplies only
/// the reference plane, never historical geometry or pixels.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_title_input(
    program: &PreparedVisualProgram,
    scope: &PreparedTimelineClipInputPlan,
    frozen: mondrian_effects::PreparedEffectTemporalProgram,
    request: EffectTemporalExecutionRequest,
    input: EffectProcessorInputRequest,
    resolve: &mut impl ClipSourceResolver,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
    if let Some(anchor) = scope.title_domain
        && (input.frame_extent != anchor.image.extent()
            || input.sampling != anchor.image.sampling())
    {
        return Err(unavailable(
            "title request changed the entering image plane or sampling",
        ));
    }
    if frozen.image_scale_requirement() == mondrian_effects::EffectImageScaleRequirement::Unit
        && !input.sampling.is_unit_scale()
    {
        return Err(unavailable(
            "title upstream program requires unit-scale input sampling",
        ));
    }
    // A Generator can cut every raw Title dependency. Its upstream value uses
    // the actual entering plane, not a glyph crop that this program never reads.
    // Keep the same frozen program, source owner and scoped execution bank.
    if frozen.source_times().is_empty() {
        let request = EffectTemporalExecutionRequest::new(
            request.generation(),
            request.continuity(),
            input.time,
            input.frame_extent,
            input.sampling,
            input.region.pixel_roi(input.frame_extent, [0, 0])?,
            request.cancellation().clone(),
        )
        .with_output_frame_seed(request.output_frame_seed());
        let frozen = FrozenTimelineTemporalInput { program: frozen, sources: Arc::from([]) };
        let batch = frozen
            .bind_for(scope.placement, &request, TemporalBatchRole::ProcessorInput)
            .map_err(unavailable)?;
        admit(batch.effect_demands().coverage_bytes())?;
        let frames = resolve.resolve(Some(scope), &batch, admit, control)?;
        return batch.prepare_scoped_processor_input(frames, scope.clone(), [0, 0], admit);
    }
    let anchor = scope
        .title_domain
        .ok_or_else(|| unavailable("title input has no original producer image plane"))?;
    let (domain, sources) = title_source_domain(
        program,
        scope,
        frozen.source_times(),
        resolve,
        input.deadline,
        admit,
        control,
    )?;
    let mut origin = [0; 2];
    for (axis, value) in origin.iter_mut().enumerate() {
        *value = i32::try_from(
            i64::from(domain.image.origin()[axis]) - i64::from(anchor.image.origin()[axis]),
        )
        .map_err(|_| unavailable("title image origin overflows the entering reference plane"))?;
    }
    let extent = domain.image.extent();
    let request = EffectTemporalExecutionRequest::new(
        request.generation(),
        request.continuity(),
        input.time,
        extent,
        domain.image.sampling(),
        input.region.pixel_roi(extent, origin)?,
        request.cancellation().clone(),
    )
    .with_output_frame_seed(request.output_frame_seed());
    let frozen = FrozenTimelineTemporalInput { program: frozen, sources: sources.into() };
    let mut batch = frozen
        .bind_for(scope.placement, &request, TemporalBatchRole::ProcessorInput)
        .map_err(unavailable)?;
    batch.title_domain = Some(domain);
    let selected = scope.clone().with_title_image_domain(domain).map_err(unavailable)?;
    let frames = if batch.source_demands().is_empty() {
        selected.prepare_sources(
            &batch,
            domain.image.working_color_space(),
            &mut |_, _| Err(unavailable("empty title demand requested pixels")),
            admit,
            control,
        )?
    } else {
        resolve.resolve(Some(&selected), &batch, admit, control)?
    };
    batch.prepare_scoped_processor_input(frames, selected, origin, admit)
}

fn check_authority(
    authority: &TimelineFrameExecutionAuthority,
) -> Result<(), EffectTemporalExecutionError> {
    if authority.cancellation().is_canceled() {
        Err(EffectTemporalExecutionError::Canceled)
    } else {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn title_source_domain(
    program: &PreparedVisualProgram,
    scope: &PreparedTimelineClipInputPlan,
    times: &[TimelineTime],
    resolve: &mut impl ClipSourceResolver,
    deadline: std::time::Instant,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<
    (
        TimelineTemporalTitleImageDomain,
        Vec<TimelineTemporalSource>,
    ),
    EffectTemporalExecutionError,
> {
    let anchor = scope
        .title_domain
        .ok_or_else(|| unavailable("title input has no original producer image plane"))?;
    let count = times.len();
    let backing = count
        .checked_mul(
            std::mem::size_of::<crate::BasicTitleRasterMetadata>()
                + std::mem::size_of::<TimelineTemporalSource>(),
        )
        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
    admit(backing)?;
    let mut metadata = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    let contract = program.materialization_contract();
    for &time in times {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let source = program.temporal_source_at(scope.placement, time).map_err(unavailable)?;
        let TimelineTemporalSource::BasicTitle { title } = &source else {
            return Err(unavailable("title input changed its frozen source family"));
        };
        let geometry =
            resolve.title_metadata(scope, title, anchor.producer_resolution, deadline, control)?;
        let identity = crate::basic_title_raster_request_identity(
            title,
            contract.author_resolution(),
            contract.title_safe_margin(),
            anchor.producer_resolution,
            anchor.image.working_color_space(),
            contract.sample_aspect_ratio(),
        );
        if !geometry.matches_request(identity) || geometry.face_fingerprint() != anchor.font_binding
        {
            return Err(unavailable(
                "title geometry changed its original request or static font",
            ));
        }
        metadata.push(geometry);
        sources.push(source);
    }
    let domain = TimelineTemporalTitleImageDomain {
        image: crate::BasicTitleImageDomain::from_metadata(metadata).map_err(unavailable)?,
        producer_resolution: anchor.producer_resolution,
        font_binding: anchor.font_binding,
    };
    Ok((domain, sources))
}

/// One CPU job's source-materialization seam. Semantic plans may be reused;
/// this authority and callback live only for the actual dispatched operation.
pub struct TimelineProcessorInputExecution<'a> {
    authority: TimelineFrameExecutionAuthority,
    resolve: SourceResolver<'a>,
}

impl<'a> TimelineProcessorInputExecution<'a> {
    pub fn new(
        authority: TimelineFrameExecutionAuthority,
        resolve: &'a mut TimelineProcessorSourceResolver<'a>,
    ) -> Self {
        Self {
            authority,
            resolve: SourceResolver::ClipOnly(resolve),
        }
    }

    /// Use a single producer owner for both input roles. An endpoint's upstream
    /// Clip requests reenter this same owner after named preparation returns.
    pub fn with_sources(
        authority: TimelineFrameExecutionAuthority,
        sources: &'a mut dyn TimelineProcessorSources,
    ) -> Self {
        Self {
            authority,
            resolve: SourceResolver::Shared(sources),
        }
    }

    pub const fn authority(&self) -> &TimelineFrameExecutionAuthority {
        &self.authority
    }

    pub fn with_clip_inputs<T>(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        current: Option<&crate::CpuColorFrame>,
        working_space: mondrian_core::WorkingColorSpace,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        run: impl FnOnce(&mut mondrian_effects::EffectProcessorControl<'_>) -> T,
    ) -> Result<T, TimelineTemporalPreparationError> {
        let fetch = ScopedClipSources {
            sources: &mut self.resolve,
            plan,
            current,
            working_space,
            authority: &self.authority,
        };
        let owner = plan.bind(&self.authority);
        let mut service = plan.program.clip_processor_inputs_with_scopes(
            plan.placement,
            &owner,
            Some(plan),
            fetch,
        )?;
        Ok(control.with_borrowed_input_service(&mut service, run))
    }

    /// Bind the original named occurrence to this job's producer. The incoming
    /// stack scope is installed by the compositor inside `run`; every fetch
    /// checks that exact compiler origin, invocation time and working space.
    pub fn with_transition_inputs<T>(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        sequence_time: TimelineTime,
        working_space: mondrian_core::WorkingColorSpace,
        control: &mut EffectProcessorControl<'_>,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> Result<T, EffectTemporalExecutionError> {
        check_authority(&self.authority)?;
        if !matches!(
            binding.occurrence_id(),
            mondrian_effects::EffectProcessorOccurrenceId::VideoTransition(_)
        ) {
            return Err(unavailable(
                "Transition source dispatch requires its original author occurrence",
            ));
        }
        if matches!(self.resolve, SourceResolver::ClipOnly(_)) {
            return Err(unavailable(
                "Clip-only producer cannot resolve named Transition inputs",
            ));
        }
        let mut service = TransitionProcessorInputs {
            resolve: &mut self.resolve,
            authority: &self.authority,
            binding,
            sequence_time,
            working_space,
        };
        Ok(control.with_borrowed_input_service(&mut service, run))
    }
}

struct TransitionProcessorInputs<'borrow, 'job> {
    resolve: &'borrow mut SourceResolver<'job>,
    authority: &'borrow TimelineFrameExecutionAuthority,
    binding: &'borrow EffectProcessorNamedInputBinding,
    sequence_time: TimelineTime,
    working_space: mondrian_core::WorkingColorSpace,
}

impl TransitionProcessorInputs<'_, '_> {
    fn with_clip_service<T>(
        &mut self,
        control: &mut EffectProcessorControl<'_>,
        run: impl FnOnce(
            &mut dyn EffectProcessorInputService,
            &mut EffectProcessorControl<'_>,
        ) -> Result<T, EffectTemporalExecutionError>,
    ) -> Result<T, EffectTemporalExecutionError> {
        check_authority(self.authority)?;
        let scope = control
            .input_scope::<PreparedTimelineClipInputPlan>()
            .ok_or_else(|| unavailable("upstream Clip input has no original placement scope"))?;
        let working_space = scope.source_context().map_or(self.working_space, |context| {
            context.color_context().working_color_space()
        });
        let owner = scope.bind(self.authority);
        let fetch = ScopedClipSources {
            sources: self.resolve,
            plan: &scope,
            current: None,
            working_space,
            authority: self.authority,
        };
        let mut service = scope
            .program
            .clip_processor_inputs_with_scopes(scope.placement, &owner, Some(&scope), fetch)
            .map_err(unavailable)?;
        let result = run(&mut service, control);
        check_authority(self.authority)?;
        result
    }

    fn check_scope(
        &self,
        binding: &EffectProcessorNamedInputBinding,
        control: &EffectProcessorControl<'_>,
    ) -> Result<mondrian_core::WorkingColorSpace, EffectTemporalExecutionError> {
        check_authority(self.authority)?;
        let scope = control
            .input_scope::<crate::TimelineTransitionInputScope>()
            .ok_or_else(|| unavailable("Transition input has no original invocation scope"))?;
        if !scope.binding().shares_origin(binding)
            || !scope.is_within_invocation(self.binding, self.sequence_time, self.working_space)
            || (scope.working_color_space() != self.working_space
                && scope.source_context().is_none_or(|context| {
                    context.color_context().working_color_space() != scope.working_color_space()
                }))
        {
            return Err(unavailable(
                "Transition input belongs to another origin, invocation or color context",
            ));
        }
        Ok(scope.working_color_space())
    }
}

impl EffectProcessorInputService for TransitionProcessorInputs<'_, '_> {
    fn prepare_shared_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        if source != EffectProcessorSharedInput::Common {
            return Err(unavailable(
                "Transition backdrop requires the common input producer",
            ));
        }
        let working_space = self.check_scope(binding, control)?;
        let result = match self.resolve {
            SourceResolver::Shared(sources) => sources.prepare_transition_backdrop(
                binding,
                request,
                self.authority,
                working_space,
                admit,
                control,
            ),
            SourceResolver::ClipOnly(_) => Err(unavailable("producer has no Transition backdrop")),
        };
        check_authority(self.authority)?;
        result
    }
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        super::clip_inputs::ready(self.prepare_input_plan(stage, request, admit, control)?)
    }
    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        self.with_clip_service(control, |service, control| {
            service.prepare_input_plan(stage, request, admit, control)
        })
    }
    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        if matches!(
            binding.occurrence_id(),
            mondrian_effects::EffectProcessorOccurrenceId::Effect(_)
        ) {
            self.with_clip_service(control, |service, control| {
                service.prepare_named_input_plan(binding, slot, request, admit, control)
            })
        } else {
            self.prepare_named_input(binding, slot, request, admit, control).map(Into::into)
        }
    }
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::EffectProcessorInputPreparation, EffectTemporalExecutionError>
    {
        if matches!(
            binding.occurrence_id(),
            mondrian_effects::EffectProcessorOccurrenceId::Effect(_)
        ) {
            self.with_clip_service(control, |service, control| {
                service.prepare_shared_input_plan(binding, source, request, admit, control)
            })
        } else {
            self.prepare_shared_input(binding, source, request, admit, control)
                .map(Into::into)
        }
    }

    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let working_space = self.check_scope(binding, control)?;
        if slot >= 2 {
            return Err(unavailable(
                "Transition input belongs to another origin, invocation, slot or color context",
            ));
        }
        let result = match self.resolve {
            SourceResolver::Shared(sources) => sources.prepare_transition_input(
                binding,
                slot,
                request,
                self.authority,
                working_space,
                admit,
                control,
            ),
            SourceResolver::ClipOnly(_) => Err(unavailable("producer has no named inputs")),
        };
        check_authority(self.authority)?;
        result
    }
}

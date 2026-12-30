//! Source materialization borrowed by one original Export processor invocation.

use super::*;
use mondrian_effects::{CompiledEffectGraph, EffectProcessorControl, EffectTemporalExecutionError};
use mondrian_renderer::{
    PreparedTimelineClipInputPlan, PreparedTimelineTemporalMediaInput,
    TimelineFrameExecutionAuthority, TimelinePictureSource,
};

const MAX_SOURCE_DEMANDS: usize = 256;

/// One ordered Export invocation borrows its existing source owner and decoder.
/// Frozen named work never retains either mutable service, or a second bank.
pub(super) struct ExportTimelineProcessorSources<'job, 'facts> {
    pub(super) sources: &'job mut ExportProcessorSources<'facts>,
    pub(super) decode: &'job mut PreviewDecodeSessionContext,
    pub(super) titles: &'job mut BasicTitleRasterizer,
    pub(super) node: &'job PreparedVisualFrameNode<Vec<PreparedExportHeterogeneousElement>>,
    pub(super) cpu: mondrian_renderer::TimelineCpuVisualExecutionLease,
    pub(super) visual: &'job PreparedTimelineVisualSnapshot,
}

// Keep producer errors separate from the invocation's typed refusal/cancellation.
enum TitleInputError {
    Raster(mondrian_renderer::BasicTitleRasterError),
    Admission(EffectTemporalExecutionError),
}
impl From<mondrian_renderer::BasicTitleRasterError> for TitleInputError {
    fn from(error: mondrian_renderer::BasicTitleRasterError) -> Self {
        Self::Raster(error)
    }
}

fn title_input_error(error: TitleInputError) -> EffectTemporalExecutionError {
    match error {
        TitleInputError::Admission(error) => error,
        TitleInputError::Raster(error) => {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: error.to_string() }
                .into()
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn materialize_title_sample(
    titles: &mut BasicTitleRasterizer,
    materialization: PreparedVisualMaterializationContract,
    domain: mondrian_renderer::TimelineTemporalTitleImageDomain,
    title: &mondrian_core::EvaluatedBasicTitle,
    space: WorkingColorSpace,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<CpuColorFrame, EffectTemporalExecutionError> {
    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
    let request = mondrian_renderer::basic_title_raster_request_identity(
        title,
        materialization.author_resolution(),
        materialization.title_safe_margin(),
        domain.producer_resolution(),
        space,
        materialization.sample_aspect_ratio(),
    );
    let raster = titles
        .rasterize_with_admission::<TitleInputError>(
            title,
            materialization.author_resolution(),
            materialization.title_safe_margin(),
            domain.producer_resolution(),
            space,
            materialization.sample_aspect_ratio(),
            |bytes| {
                control.check().map_err(|_| {
                    TitleInputError::Admission(EffectTemporalExecutionError::Canceled)
                })?;
                admit(bytes).map_err(TitleInputError::Admission)
            },
        )
        .map_err(title_input_error)?;
    if !raster.matches_request(request)
        || raster.diagnostics().face_fingerprint != domain.font_fingerprint()
    {
        return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
            reason: "temporal title changed its original request or font binding".into(),
        }
        .into());
    }
    domain
        .image()
        .materialize::<TitleInputError>(
            &raster,
            |bytes| {
                let peak = bytes.checked_add(raster.retained_bytes()).ok_or(
                    TitleInputError::Admission(
                        EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                    ),
                )?;
                admit(peak).map_err(TitleInputError::Admission)
            },
            || {
                control
                    .check()
                    .map_err(|_| TitleInputError::Admission(EffectTemporalExecutionError::Canceled))
            },
        )
        .map_err(title_input_error)
}

/// Produce the frozen title wave through this job's original rasterizer. The
/// transient replies are not a cache; equal requests share the already-held crop.
pub(super) fn rasterize_title_wave(
    titles: &mut BasicTitleRasterizer,
    input: &mondrian_renderer::PreparedTimelineTemporalTitleInput,
    space: WorkingColorSpace,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<Vec<mondrian_renderer::BasicTitleRasterFrame>, EffectTemporalExecutionError> {
    let materialization = input.materialization_contract();
    let count = input.source_samples().len();
    if count > MAX_SOURCE_DEMANDS {
        return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
            reason: "title source wave exceeds the original host frame limit".into(),
        }
        .into());
    }
    let mut held = count
        .checked_mul(std::mem::size_of::<mondrian_renderer::BasicTitleRasterFrame>())
        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
    admit(held)?;
    let mut rasters: Vec<mondrian_renderer::BasicTitleRasterFrame> = Vec::with_capacity(count);
    for (_, title) in input.source_samples() {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let request = mondrian_renderer::basic_title_raster_request_identity(
            title,
            materialization.author_resolution(),
            materialization.title_safe_margin(),
            input.producer_resolution(),
            space,
            materialization.sample_aspect_ratio(),
        );
        if let Some(raster) = rasters.iter().find(|raster| raster.matches_request(request)) {
            rasters.push(raster.clone());
            continue;
        }
        let raster = titles
            .rasterize_with_admission::<TitleInputError>(
                title,
                materialization.author_resolution(),
                materialization.title_safe_margin(),
                input.producer_resolution(),
                space,
                materialization.sample_aspect_ratio(),
                |bytes| {
                    control.check().map_err(|_| {
                        TitleInputError::Admission(EffectTemporalExecutionError::Canceled)
                    })?;
                    let peak = held.checked_add(bytes).ok_or(TitleInputError::Admission(
                        EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                    ))?;
                    admit(peak).map_err(TitleInputError::Admission)
                },
            )
            .map_err(title_input_error)?;
        held = held
            .checked_add(raster.retained_bytes())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        rasters.push(raster);
    }
    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
    Ok(rasters)
}

impl ExportTimelineProcessorSources<'_, '_> {
    fn clip_source_color<'a>(
        &'a self,
        plan: &'a PreparedTimelineClipInputPlan,
    ) -> Result<&'a ProgramColorContext, EffectTemporalExecutionError> {
        let context = plan.source_context();
        if let Some(context) = context {
            self.validate_context(context)?;
            if !plan.belongs_to_frame(context.program(), context.execution_request()) {
                return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: "Clip source differs from its original frame descriptor".into(),
                }
                .into());
            }
        }
        Ok(context.map_or(self.sources.color_context, |context| {
            context.color_context()
        }))
    }

    fn prepare_named(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: Option<u16>,
        request: mondrian_effects::EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let scoped = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .and_then(|scope| scope.source_context().cloned());
        let root = self.node.source_context();
        let node = scoped.as_deref().unwrap_or(&root);
        self.validate_context(node)?;
        mondrian_renderer::PreparedTimelineCompositeInput::prepare_transition_from_context(
            node,
            binding,
            slot,
            request,
            self.cpu.clone(),
            &mut |element, plan, temporal, admit, control| {
                self.prepare_element(
                    node,
                    element,
                    plan,
                    temporal,
                    request.deadline,
                    admit,
                    control,
                )
            },
            admit,
            control,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_runtime_child(
        &mut self,
        node: &mondrian_renderer::PreparedVisualFrameSourceContext,
        placement: mondrian_core::timeline_data::TimelineClipExecutionRef,
        source: &mondrian_renderer::TimelineTemporalSource,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let authority = &self.sources.authority;
        let cancellation = authority.cancellation().with_deadline(
            authority.cancellation().deadline().map_or(deadline, |own| own.min(deadline)),
        );
        let mut closure = mondrian_renderer::prepare_nested_visual_frame_closure(
            node,
            placement,
            source,
            PreparedVisualNestedSample::ProcessorInput,
            PreparedVisualChildCanvasPolicy::Authored,
            |id| Ok(self.visual.program_by_id(id)),
            |program, position, resolution, _color_context, _| {
                let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                let mut evaluation = *node.execution_request().evaluation();
                evaluation.position = position;
                let frame = mondrian_renderer::prepare_timeline_frame_execution_uncached(
                    program,
                    TimelineFrameExecutionRequest::new(
                        evaluation,
                        authority.generation(),
                        authority.continuity(),
                        extent,
                        extent.full_frame_roi(),
                        cancellation.clone(),
                    ),
                )
                .map_err(|error| error.to_string())?;
                let frame = frame
                    .bind_temporal_media_image_domains(|input| {
                        export_temporal_media_image_domain(
                            self.sources.media,
                            input.media(),
                            resolution,
                            _color_context,
                        )
                    })
                    .map_err(|error| error.to_string())?;
                Ok(PreparedVisualFrameEvaluation::new(frame, ()))
            },
        )
        .map_err(
            |error| mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: error.to_string(),
            },
        )?;
        let mut producer_failure = None;
        let bound = closure.bind_temporal_title_images(|node, input| {
            rasterize_title_wave(
                self.titles,
                input,
                node.color_context().working_color_space(),
                admit,
                control,
            )
            .map_err(|error| {
                let reason = error.to_string();
                producer_failure = Some(error);
                mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                    clip_id: input.title().placement.clip_id,
                    reason,
                }
            })
        });
        if let Err(error) = bound {
            return Err(producer_failure.unwrap_or_else(|| {
                mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: error.to_string(),
                }
                .into()
            }));
        }
        self.prepare_child_source(
            &closure,
            closure.root(),
            placement,
            plan,
            deadline,
            admit,
            control,
        )
    }

    fn title_materialization(
        &self,
        plan: &PreparedTimelineClipInputPlan,
        working_space: WorkingColorSpace,
    ) -> Result<PreparedVisualMaterializationContract, EffectTemporalExecutionError> {
        let context = plan.source_context();
        let materialization = if let Some(context) = context {
            self.validate_context(context)?;
            if !plan.belongs_to_frame(context.program(), context.execution_request())
                || working_space != context.color_context().working_color_space()
            {
                return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: "title geometry changed its original Export context".into(),
                }
                .into());
            }
            context.materialization_contract()
        } else {
            if !plan.belongs_to_frame(
                self.node.program(),
                self.node.evaluation().execution_request(),
            ) || working_space != self.node.color_context().working_color_space()
            {
                return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: "title geometry changed its original Export node".into(),
                }
                .into());
            }
            self.node.materialization_contract()
        };
        Ok(materialization)
    }

    fn validate_context(
        &self,
        context: &mondrian_renderer::PreparedVisualFrameSourceContext,
    ) -> Result<(), EffectTemporalExecutionError> {
        if Arc::ptr_eq(context.program(), self.node.program())
            || self
                .visual
                .program_by_id(context.program().sequence_id())
                .is_some_and(|program| Arc::ptr_eq(&program, context.program()))
        {
            Ok(())
        } else {
            Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "runtime source changed the original frozen Program".into(),
            }
            .into())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_element(
        &mut self,
        node: &mondrian_renderer::PreparedVisualFrameSourceContext,
        element: &TimelineRenderPlanElement,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        temporal: Option<&TimelineTemporalDemandBatch>,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        if let Some(batch) = temporal {
            return self.prepare_temporal_source(node, element, plan, batch, admit, control);
        }
        if let TimelineRenderPlanElement::NestedSequence(nested) = element {
            return self.prepare_runtime_child(
                node,
                nested.placement,
                &nested.temporal_source(),
                plan,
                deadline,
                admit,
                control,
            );
        }
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        if let TimelineRenderPlanElement::BasicTitle(title) = element {
            let authority = &self.sources.authority;
            let cancellation = authority.cancellation().with_deadline(
                authority.cancellation().deadline().map_or(deadline, |own| own.min(deadline)),
            );
            let owner = plan.bind(&TimelineFrameExecutionAuthority::new(
                authority.generation(),
                authority.continuity(),
                cancellation,
            ));
            if let Some(input) = mondrian_renderer::PreparedTimelineTemporalTitleInput::prepare(
                node.program(),
                title,
                &owner,
            )
            .map_err(|error| unavailable(error.to_string()))?
            {
                let raw = rasterize_title_wave(
                    self.titles,
                    &input,
                    node.color_context().working_color_space(),
                    admit,
                    control,
                )?;
                let batch = input
                    .bind_images(&owner, &raw, node.color_context().working_color_space())
                    .map_err(|error| unavailable(error.to_string()))?;
                return self.prepare_temporal_source(node, element, plan, &batch, admit, control);
            }
            let materialization = node.materialization_contract();
            let raster = self
                .titles
                .rasterize_with_admission(
                    &title.title,
                    materialization.author_resolution(),
                    materialization.title_safe_margin(),
                    node.execution_resolution(),
                    node.color_context().working_color_space(),
                    materialization.sample_aspect_ratio(),
                    |bytes| {
                        if control.check().is_err() || Instant::now() >= deadline {
                            return Err(TitleInputError::Admission(
                                EffectTemporalExecutionError::Canceled,
                            ));
                        }
                        admit(bytes).map_err(TitleInputError::Admission)
                    },
                )
                .map_err(|error| match error {
                    TitleInputError::Admission(error) => error,
                    TitleInputError::Raster(error) => {
                        unavailable(format!("Basic Title generation failed closed: {error}"))
                    }
                })?;
            let processor_input_plan = title
                .effect_graph
                .requires_processor_input_service()
                .then(|| {
                    plan.as_ref()
                        .clone()
                        .with_title_raster(&raster, node.execution_resolution())
                        .map(Arc::new)
                        .map_err(|error| unavailable(error.to_string()))
                })
                .transpose()?;
            let source_to_display_affine = raster.sampled_source_to_author();
            let frame = raster.into_frame();
            // The crop affine maps these actual raster pixels to author
            // coordinates; using the full canvas here would scale twice.
            let source_authoring = Resolution {
                width: frame.descriptor().width,
                height: frame.descriptor().height,
            };
            return Ok(mondrian_renderer::TimelineCompositeInputSource::Pixels {
                placement: title.placement,
                frame,
                source_authoring,
                source_to_display_affine,
                processor_input_plan,
            });
        }
        let TimelineRenderPlanElement::Media(media) = element else {
            return Err(unavailable(
                "Export source has no admitted image recipe".into(),
            ));
        };
        let extent = node.execution_resolution();
        let (key, prepared) = prepare_export_media_decode(
            self.sources.media,
            media,
            Some(extent),
            node.color_context(),
            None,
            ExportDecodedSourceRoute::CpuWorking,
        )
        .map_err(unavailable)?;
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let cached = self.sources.cached(&key).map_err(unavailable)?;
        let (width, height) = mondrian_media::preview::fit_target_size(
            prepared.source_resolution.width,
            prepared.source_resolution.height,
            Some(prepared.decode_resolution.width),
            Some(prepared.decode_resolution.height),
        );
        // The producer peak coexists with all earlier frozen inputs.
        // Codec internals and cache backing keep their original owner.
        let bytes = if let Some(frame) = &cached {
            frame
                .cpu_frame()
                .map_err(unavailable)?
                .rgba_f32()
                .data
                .capacity()
                .checked_mul(std::mem::size_of::<[f32; 4]>())
        } else {
            (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4 * std::mem::size_of::<[f32; 4]>()))
        }
        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(bytes)?;
        // Count actual resolution even on cache hits, after admission.
        let (_, prepared) = prepare_export_media_decode(
            self.sources.media,
            media,
            Some(extent),
            node.color_context(),
            self.sources.input_counts.as_deref_mut(),
            ExportDecodedSourceRoute::CpuWorking,
        )
        .map_err(unavailable)?;
        let decoded = if let Some(frame) = cached {
            frame
        } else {
            let cancellation = self.sources.authority.cancellation();
            let deadline = cancellation.deadline().map_or(deadline, |own| own.min(deadline));
            let cancellation = cancellation.with_deadline(deadline);
            let decoded = decode_video_layer_scaled(
                prepared,
                ExportVideoLayerDecodeExecutionContext {
                    color_session: &mut self.sources.color,
                    decode_context: self.decode,
                    cancellation: &cancellation,
                    route: ExportDecodedSourceRoute::CpuWorking,
                    native_import_support: None,
                    temporal_working_sources: None,
                },
            )
            .map_err(unavailable)?;
            validate_decoded(&key, &decoded).map_err(unavailable)?;
            if let Some(diagnostics) = self.sources.stage_diagnostics.as_deref_mut() {
                diagnostics.accumulate(decoded.stage_diagnostics);
            }
            decoded
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        Ok(mondrian_renderer::TimelineCompositeInputSource::Pixels {
            placement: media.placement,
            frame: decoded.cpu_frame().cloned().map_err(unavailable)?,
            source_authoring: decoded.source_resolution,
            source_to_display_affine: decoded.picture_geometry.source_to_display_affine(),
            processor_input_plan: media
                .effect_graph
                .requires_processor_input_service()
                .then(|| plan.clone()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_temporal_source(
        &mut self,
        context: &mondrian_renderer::PreparedVisualFrameSourceContext,
        element: &TimelineRenderPlanElement,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let (authoring, affine) = match element {
            TimelineRenderPlanElement::Media(media) => {
                let mut original = media.clone();
                original.effect_graph = batch.graph().clone();
                let resolution = context.execution_resolution();
                let (_, request) = prepare_export_media_decode(
                    self.sources.media,
                    &original,
                    Some(resolution),
                    context.color_context(),
                    None,
                    ExportDecodedSourceRoute::CpuWorking,
                )
                .map_err(unavailable)?;
                (
                    request.source_resolution,
                    request.picture_geometry.source_to_display_affine(),
                )
            }
            TimelineRenderPlanElement::SolidColor(_) => (
                context.materialization_contract().author_resolution(),
                [1., 0., 0., 0., 1., 0.],
            ),
            TimelineRenderPlanElement::BasicTitle(_) => {
                if let Some(domain) = batch.title_image_domain() {
                    let extent = domain.image().extent();
                    (
                        Resolution { width: extent.width(), height: extent.height() },
                        domain.image().sampled_source_to_author(),
                    )
                } else if batch.source_demands().is_empty() {
                    (context.execution_resolution(), [1., 0., 0., 0., 1., 0.])
                } else {
                    return Err(unavailable(
                        "title batch lost its bound image domain".into(),
                    ));
                }
            }
            _ => {
                return Err(unavailable(
                    "temporal child source has no admitted image producer".into(),
                ))
            }
        };
        let frames = mondrian_renderer::TimelineProcessorSources::resolve_clip(
            self,
            plan,
            batch,
            None,
            context.color_context().working_color_space(),
            admit,
            control,
        )?;
        mondrian_renderer::TimelineCompositeInputSource::temporal(
            batch,
            frames,
            plan.clone(),
            context.color_context().clone(),
            authoring,
            affine,
            admit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_child_source(
        &mut self,
        closure: &PreparedVisualFrameClosure<()>,
        node_id: mondrian_renderer::PreparedVisualFrameNodeId,
        placement: TimelineClipExecutionRef,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: &str| mondrian_effects::EffectExecutionError::InputUnavailable {
            reason: reason.to_owned(),
        };
        let node = closure.node(node_id).ok_or_else(|| unavailable("missing frozen child node"))?;
        let input = mondrian_renderer::PreparedTimelineCompositeInput::prepare_frame(
            node,
            self.cpu.clone(),
            &mut |element, plan, temporal, admit, control| {
                if let Some(batch) = temporal
                    && matches!(element, TimelineRenderPlanElement::NestedSequence(_))
                {
                    return mondrian_renderer::TimelineCompositeInputSource::temporal_nested(
                        closure,
                        node,
                        batch,
                        plan.clone(),
                        &mut |child, admit, control| {
                            self.prepare_child_source(
                                closure,
                                child,
                                batch.placement(),
                                plan,
                                deadline,
                                admit,
                                control,
                            )
                        },
                        admit,
                        control,
                    );
                }
                if temporal.is_none()
                    && let TimelineRenderPlanElement::NestedSequence(nested) = element
                {
                    let child = node
                        .nested_child(nested.placement, PreparedVisualNestedSample::Current)
                        .ok_or_else(|| unavailable("missing canonical child binding"))?;
                    self.prepare_child_source(
                        closure,
                        child,
                        nested.placement,
                        plan,
                        deadline,
                        admit,
                        control,
                    )
                } else {
                    self.prepare_element(
                        &node.source_context(),
                        element,
                        plan,
                        temporal,
                        deadline,
                        admit,
                        control,
                    )
                }
            },
            admit,
            control,
        )?;
        mondrian_renderer::TimelineCompositeInputSource::deferred(
            placement,
            input,
            node.color_context().clone(),
            node.author_resolution(),
            [1., 0., 0., 0., 1., 0.],
            Some(plan.clone()),
            admit,
        )
    }
}

impl mondrian_renderer::TimelineProcessorSources for ExportTimelineProcessorSources<'_, '_> {
    fn prepare_adjustment_backdrop(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        image: mondrian_effects::EffectProcessorInputImage,
        _: &TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let root = self.node.source_context();
        let context = plan.source_context().map_or(&root, |context| context.as_ref());
        self.validate_context(context)?;
        mondrian_renderer::PreparedTimelineCompositeInput::prepare_adjustment_backdrop(
            context,
            plan,
            image,
            deadline,
            self.cpu.clone(),
            &mut |element, scope, temporal, admit, control| {
                self.prepare_element(context, element, scope, temporal, deadline, admit, control)
            },
            admit,
            control,
        )
    }

    fn prepare_picture_source(
        &mut self,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        element: &TimelineRenderPlanElement,
        read_pixels: bool,
        authority: &TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<TimelinePictureSource, EffectTemporalExecutionError> {
        let root = self.node.source_context();
        let context = plan.source_context().map_or(&root, |context| context.as_ref());
        self.validate_context(context)?;
        if !plan.belongs_to_frame(context.program(), context.execution_request()) {
            return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "named picture changed its original Export frame".into(),
            }
            .into());
        }
        if let TimelineRenderPlanElement::Media(media) = element {
            let authority = TimelineFrameExecutionAuthority::new(
                authority.generation(),
                authority.continuity(),
                authority.cancellation().with_deadline(deadline),
            );
            let attempt = plan.bind(&authority);
            let unavailable = |error: mondrian_renderer::TimelineTemporalPreparationError| {
                mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: error.to_string(),
                }
            };
            if let Some(input) =
                PreparedTimelineTemporalMediaInput::prepare(context.program(), media, &attempt)
                    .map_err(unavailable)?
            {
                let resolution = context.execution_resolution();
                let domain = if input.source_samples().len() == 0 {
                    (
                        attempt.frame_extent(),
                        context
                            .materialization_contract()
                            .image_sampling(resolution)
                            .map_err(|error| unavailable(error.into()))?,
                    )
                } else {
                    export_temporal_media_image_domain(
                        self.sources.media,
                        media,
                        resolution,
                        context.color_context(),
                    )
                    .map_err(unavailable)?
                };
                let batch = input.bind_image_domain(&attempt, domain).map_err(unavailable)?;
                let frames = if read_pixels {
                    Some(self.resolve_clip(
                        plan,
                        &batch,
                        None,
                        context.color_context().working_color_space(),
                        admit,
                        control,
                    )?)
                } else {
                    None
                };
                return batch.prepare_named_picture(plan, frames, admit);
            }
        }
        if let TimelineRenderPlanElement::NestedSequence(nested) = element {
            let visual = self.visual;
            if let Some(source) = plan.prepare_temporal_nested_picture(
                nested,
                context,
                PreparedVisualChildCanvasPolicy::Authored,
                |id| Ok(visual.program_by_id(id)),
                authority,
                deadline,
                read_pixels,
                &mut |demand, admit, control| {
                    self.prepare_runtime_child(
                        context,
                        demand.placement,
                        &demand.source,
                        plan,
                        deadline,
                        admit,
                        control,
                    )
                },
                admit,
                control,
            )? {
                return Ok(source);
            }
        }
        self.prepare_element(context, element, plan, None, deadline, admit, control)
            .map(TimelinePictureSource::Raw)
    }

    fn validate_clip_scope(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        working_space: WorkingColorSpace,
    ) -> Result<(), EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let context = plan
            .source_context()
            .ok_or_else(|| unavailable("recursive Clip has no frozen Export context".into()))?;
        self.node
            .source_context()
            .validate_processor_input_descendant(
                context,
                mondrian_renderer::PreparedVisualChildCanvasPolicy::Authored,
                |id| Ok(self.visual.program_by_id(id)),
            )
            .map_err(unavailable)?;
        if !plan.belongs_to_frame(context.program(), context.execution_request())
            || working_space != context.color_context().working_color_space()
        {
            return Err(unavailable(
                "recursive Clip changed its original Export frame or color".into(),
            ));
        }
        Ok(())
    }

    fn prepare_clip_source(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        _: &TimelineFrameExecutionAuthority,
        working_space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<mondrian_effects::PreparedEffectProcessorInput>, EffectTemporalExecutionError>
    {
        let [demand] = batch.source_demands() else {
            return Ok(None);
        };
        if !matches!(
            demand.source,
            mondrian_renderer::TimelineTemporalSource::NestedSequence { .. }
        ) {
            return Ok(None);
        }
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        plan.validate_source_demands(batch)?;
        let root = self.node.source_context();
        let node = plan.source_context().map_or(&root, |context| context.as_ref());
        self.validate_context(node)?;
        if !plan.belongs_to_frame(node.program(), node.execution_request())
            || working_space != node.color_context().working_color_space()
        {
            return Err(unavailable("raw child changed its original Export context"));
        }
        let deadline = batch
            .execution_request()
            .cancellation()
            .deadline()
            .ok_or_else(|| unavailable("raw child has no bounded input deadline"))?;
        let scope_bytes =
            std::mem::size_of::<PreparedTimelineClipInputPlan>() + 2 * std::mem::size_of::<usize>();
        admit(scope_bytes)?;
        let plan = Arc::new(plan.clone());
        let source = self.prepare_runtime_child(
            node,
            demand.placement,
            &demand.source,
            &plan,
            deadline,
            &mut |bytes| {
                admit(
                    scope_bytes
                        .checked_add(bytes)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            },
            control,
        )?;
        source
            .into_raw_processor_input(
                batch.execution_request().output_time(),
                batch.execution_request().output_frame_seed(),
                working_space,
                admit,
            )
            .map(Some)
    }

    fn title_metadata(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        title: &mondrian_core::EvaluatedBasicTitle,
        producer_resolution: Resolution,
        working_space: WorkingColorSpace,
        deadline: std::time::Instant,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::BasicTitleRasterMetadata, EffectTemporalExecutionError> {
        let materialization = self.title_materialization(plan, working_space)?;
        self.titles
            .metadata_with_admission::<TitleInputError>(
                title,
                materialization.author_resolution(),
                materialization.title_safe_margin(),
                producer_resolution,
                working_space,
                materialization.sample_aspect_ratio(),
                |bytes| {
                    if control.check().is_err() || Instant::now() >= deadline {
                        return Err(TitleInputError::Admission(
                            EffectTemporalExecutionError::Canceled,
                        ));
                    }
                    if bytes != 0 {
                        return Err(TitleInputError::Raster(
                            mondrian_renderer::BasicTitleRasterError::InvalidImageDomain {
                                reason: "title geometry requested working pixels",
                            },
                        ));
                    }
                    Ok(())
                },
            )
            .map_err(title_input_error)
    }

    fn attest_current_clip_raster(
        &self,
        plan: &PreparedTimelineClipInputPlan,
        working_space: WorkingColorSpace,
    ) -> Result<bool, EffectTemporalExecutionError> {
        Ok(self.clip_source_color(plan)?.working_color_space() == working_space)
    }

    fn resolve_clip(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        working_space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let color = self.clip_source_color(plan)?.clone();
        if let Some(domain) = batch.title_image_domain() {
            let materialization = self.title_materialization(plan, working_space)?;
            admit(batch.effect_demands().coverage_bytes())?;
            return plan.prepare_sources(
                batch,
                working_space,
                &mut |demand, control| {
                    let mondrian_renderer::TimelineTemporalSource::BasicTitle { title } =
                        &demand.source
                    else {
                        return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                            reason: "title batch changed its original source family".into(),
                        }
                        .into());
                    };
                    materialize_title_sample(
                        self.titles,
                        materialization,
                        domain,
                        title,
                        working_space,
                        &mut |bytes| {
                            admit(
                                bytes.checked_add(batch.effect_demands().coverage_bytes()).ok_or(
                                    EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                                )?,
                            )
                        },
                        control,
                    )
                },
                &mut |_| Ok(()),
                control,
            );
        }
        self.sources.resolve_in_color(
            &color,
            self.decode,
            plan,
            batch,
            current,
            working_space,
            admit,
            control,
        )
    }

    fn prepare_transition_input(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: u16,
        request: mondrian_effects::EffectProcessorInputRequest,
        _: &TimelineFrameExecutionAuthority,
        working_space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let expected_space = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .and_then(|scope| {
                scope
                    .source_context()
                    .map(|context| context.color_context().working_color_space())
            })
            .unwrap_or_else(|| self.sources.color_context.working_color_space());
        if working_space != expected_space {
            return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "named Export input changed its original working space".into(),
            }
            .into());
        }
        self.prepare_named(binding, Some(slot), request, admit, control)
    }

    fn prepare_transition_backdrop(
        &mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        request: mondrian_effects::EffectProcessorInputRequest,
        _: &TimelineFrameExecutionAuthority,
        working_space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let expected_space = control
            .input_scope::<mondrian_renderer::TimelineTransitionInputScope>()
            .and_then(|scope| {
                scope
                    .source_context()
                    .map(|context| context.color_context().working_color_space())
            })
            .unwrap_or_else(|| self.sources.color_context.working_color_space());
        if working_space != expected_space {
            return Err(mondrian_effects::EffectExecutionError::InputUnavailable {
                reason: "named Export backdrop changed its original working space".into(),
            }
            .into());
        }
        self.prepare_named(binding, None, request, admit, control)
    }
}

pub(super) fn clip_input_plan(
    program: &Arc<PreparedVisualProgram>,
    owner: &TimelineFrameExecutionRequest,
    placement: TimelineClipExecutionRef,
    graph: &CompiledEffectGraph,
) -> Result<Option<Arc<PreparedTimelineClipInputPlan>>, String> {
    graph
        .requires_processor_input_service()
        .then(|| program.clip_processor_input_plan(placement, owner).map(Arc::new))
        .transpose()
        .map_err(|error| error.to_string())
}

pub(super) fn title_input_plan(
    program: &Arc<PreparedVisualProgram>,
    owner: &TimelineFrameExecutionRequest,
    placement: TimelineClipExecutionRef,
    graph: &CompiledEffectGraph,
    geometry: Option<mondrian_renderer::BasicTitleRasterMetadata>,
) -> Result<Option<Arc<PreparedTimelineClipInputPlan>>, String> {
    let Some(plan) = clip_input_plan(program, owner, placement, graph)? else {
        return Ok(None);
    };
    let geometry = geometry.ok_or("raw title input lost its original producer geometry")?;
    plan.as_ref()
        .clone()
        .with_title_metadata(
            geometry,
            Resolution {
                width: owner.frame_extent().width(),
                height: owner.frame_extent().height(),
            },
        )
        .map(Arc::new)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Borrows the job's immutable dependencies and current-frame cache. A separate
/// bounded slot can retain the last selected CPU working picture across Source loans.
pub(super) struct ExportProcessorSources<'a> {
    pub(super) authority: TimelineFrameExecutionAuthority,
    media: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    color_context: &'a ProgramColorContext,
    cache: &'a HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    temporal_working_sources: Option<&'a mut ExportTemporalWorkingSources>,
    input_counts: Option<&'a mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&'a mut RenderColorStageDiagnostics>,
    color: mondrian_renderer::RenderCpuColorExecutionSession,
}

impl<'a> ExportProcessorSources<'a> {
    pub(super) fn new(
        owner: &TimelineFrameExecutionRequest,
        cpu: &mondrian_renderer::TimelineCpuVisualExecutionLease,
        media: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
        color_context: &'a ProgramColorContext,
        cache: &'a HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
        input_counts: Option<&'a mut InputColorResolutionSourceCounts>,
        stage_diagnostics: Option<&'a mut RenderColorStageDiagnostics>,
    ) -> Self {
        Self {
            authority: TimelineFrameExecutionAuthority::new(
                owner.generation(),
                owner.continuity(),
                owner.cancellation().clone(),
            ),
            media,
            color_context,
            cache,
            temporal_working_sources: None,
            input_counts,
            stage_diagnostics,
            // Never recursively borrow the compositor's active color Session.
            color: cpu.processor_input_color_session(),
        }
    }

    pub(super) fn retain_temporal_working_sources(
        &mut self,
        sources: &'a mut ExportTemporalWorkingSources,
    ) {
        self.temporal_working_sources = Some(sources);
    }

    pub(super) fn resolve(
        &mut self,
        decode: &mut PreviewDecodeSessionContext,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        self.resolve_in_color(
            &self.color_context.clone(),
            decode,
            plan,
            batch,
            current,
            space,
            admit,
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_in_color(
        &mut self,
        color: &ProgramColorContext,
        decode: &mut PreviewDecodeSessionContext,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        plan.validate_source_demands(batch)?;
        if space != color.working_color_space() {
            return Err(unavailable(
                "processor source changed the original Export working space".into(),
            ));
        }
        if batch.source_demands().len() > MAX_SOURCE_DEMANDS {
            return Err(unavailable(
                "Export processor source batch exceeds the host demand limit".into(),
            ));
        }
        let original = plan.current_source().map_err(|error| unavailable(error.to_string()))?;
        // Metadata-only preflight precedes all new decode/color allocations.
        // Retained source tiles plus one producer's peak coexist. The ceiling
        // covers decoded RGBA, alpha normalization and two float color buffers;
        // codec/SDK internals remain owned by the existing decoder context.
        let mut producer_peak = 0usize;
        for demand in batch.source_demands() {
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            if matches!(demand.source, TimelineTemporalSource::SolidColor { .. })
                || (demand.source == original && current.is_some())
            {
                continue;
            }
            let (key, _) = prepare_request(self.media, color, demand, None).map_err(unavailable)?;
            if self.cached(&key).map_err(unavailable)?.is_none() {
                let extent = demand.effect_request.frame_extent();
                let bytes = (extent.width() as usize)
                    .checked_mul(extent.height() as usize)
                    .and_then(|pixels| pixels.checked_mul(4 * std::mem::size_of::<[f32; 4]>()))
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                producer_peak = producer_peak.max(bytes);
            }
        }
        let peak = batch
            .effect_demands()
            .coverage_bytes()
            .checked_add(producer_peak)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(peak)?;
        plan.prepare_sources(
            batch,
            space,
            &mut |demand, control| {
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                if demand.source == original
                    && let Some(frame) = current
                {
                    return Ok(frame.clone());
                }
                // The second lowering uses the same immutable facts, with no
                // retained request list or duplicate pixel cache. Record actual
                // resolution counts only here, never in the preflight pass.
                let counts = self.input_counts.as_deref_mut();
                let (key, request) =
                    prepare_request(self.media, color, demand, counts).map_err(unavailable)?;
                let decoded = if let Some(decoded) = self.cached(&key).map_err(unavailable)? {
                    decoded
                } else {
                    let decoded = decode_video_layer_scaled(
                        request,
                        ExportVideoLayerDecodeExecutionContext {
                            color_session: &mut self.color,
                            decode_context: decode,
                            cancellation: batch.execution_request().cancellation(),
                            route: ExportDecodedSourceRoute::CpuWorking,
                            native_import_support: None,
                            temporal_working_sources: self.temporal_working_sources.as_deref_mut(),
                        },
                    )
                    .map_err(unavailable)?;
                    validate_decoded(&key, &decoded).map_err(unavailable)?;
                    if let Some(diagnostics) = self.stage_diagnostics.as_deref_mut() {
                        diagnostics.accumulate(decoded.stage_diagnostics);
                    }
                    decoded
                };
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                decoded.cpu_frame().cloned().map_err(unavailable)
            },
            admit,
            control,
        )
    }

    fn cached(&self, key: &ExportDecodeCacheKey) -> Result<Option<Arc<DecodedVideoLayer>>, String> {
        self.cache
            .get(key)
            .map(|decoded| {
                validate_decoded(key, decoded)?;
                Ok(Arc::clone(decoded))
            })
            .transpose()
    }
}

fn validate_decoded(key: &ExportDecodeCacheKey, decoded: &DecodedVideoLayer) -> Result<(), String> {
    if decoded.route() != ExportDecodedSourceRoute::CpuWorking
        || decoded.source_fingerprint != key.source_fingerprint
        || decoded.video_stream_index != key.video_stream_index
    {
        return Err("processor source cache differs from the frozen CPU media contract".into());
    }
    Ok(())
}

fn prepare_request<'a>(
    dependencies: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    color: &ProgramColorContext,
    demand: &mondrian_renderer::TimelineTemporalSourceDemand,
    counts: Option<&mut InputColorResolutionSourceCounts>,
) -> Result<(ExportDecodeCacheKey, ExportVideoLayerDecodeRequest<'a>), String> {
    let TimelineTemporalSource::Media {
        ref analysis,
        asset_id,
        source_sample,
        color_space_override,
        picture_overrides,
        alpha_interpretation,
        auto_tone_map,
    } = demand.source
    else {
        return Err("dynamic nested Export source is not prepared by the original closure".into());
    };
    let identity = identity_compiled_effect_graph()
        .ok_or_else(|| "renderer could not prepare the identity Effect graph".to_owned())?;
    let media = TimelineMediaPlan {
        analysis: analysis.clone(),
        placement: demand.placement,
        asset_id,
        source_sample,
        color_space_override,
        pixel_aspect_ratio_override: picture_overrides.pixel_aspect_ratio,
        field_order_override: picture_overrides.field_order,
        alpha_interpretation,
        frame_rate_override: None,
        opacity: 1.0,
        blend_mode: mondrian_core::BlendMode::Normal,
        transform: [1., 0., 0., 0., 1., 0.],
        effect_graph: identity,
        frame_seed: 0,
        auto_tone_map,
    };
    let extent = demand.effect_request.frame_extent();
    prepare_export_media_decode(
        dependencies,
        &media,
        Some(Resolution { width: extent.width(), height: extent.height() }),
        color,
        counts,
        ExportDecodedSourceRoute::CpuWorking,
    )
}

//! Compiler-bound Clip inputs on the original source service and processor bank.
use super::*;
use mondrian_effects::{
    CompiledEffectStageBinding, EffectFloatExecutionError, EffectFloatFrameView,
    EffectFloatImageLayout, EffectFloatImageOutput, EffectFrameTileF32, EffectImageSupport,
    EffectProcessorControl, EffectProcessorInputImage, EffectProcessorInputPreparation,
    EffectProcessorInputPreparationContext, EffectProcessorInputPreparationWork,
    EffectProcessorInputRegion, EffectProcessorInputRequest, EffectProcessorInputService,
    EffectProcessorInputSupport, EffectProcessorInputWork, EffectProcessorNamedInputBinding,
    EffectProcessorResources, EffectProcessorSharedInput, EffectValueFormat,
    PreparedEffectProcessorInput,
};
use processor_inputs::{unavailable, ClipSourceResolver};

mod picture;
mod picture_grid;
use picture_grid::PictureGrid;

#[derive(Clone)]
struct SharedProducer {
    scope: Arc<PreparedTimelineClipInputPlan>,
    input: EffectProcessorSharedInput,
}

#[derive(Clone, Copy)]
pub(super) enum Address<'a> {
    Stage(&'a CompiledEffectStageBinding),
    Named(&'a EffectProcessorNamedInputBinding, u16),
    Shared(
        &'a EffectProcessorNamedInputBinding,
        EffectProcessorSharedInput,
    ),
}

pub(super) fn coverage() -> EffectValueFormat {
    EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    )
}

fn raster_layout(
    extent: EffectFrameExtent,
    format: EffectValueFormat,
    sampling: mondrian_core::ImageSampling,
) -> Result<EffectFloatImageLayout, EffectTemporalExecutionError> {
    let support = EffectImageSupport::rectangular_raster(extent, [0, 0], extent, sampling)
        .map_err(unavailable)?;
    EffectFloatImageLayout::new(Some((extent, [0, 0])), format, sampling)?
        .with_support(support)
        .map_err(unavailable)
}

fn float_error(error: EffectFloatExecutionError) -> EffectTemporalExecutionError {
    mondrian_effects::EffectExecutionError::FloatInput { error: Box::new(error) }.into()
}

pub(super) fn ready(
    prepared: EffectProcessorInputPreparation,
) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
    match prepared {
        EffectProcessorInputPreparation::Ready(input) => Ok(input),
        EffectProcessorInputPreparation::Deferred { .. } => Err(unavailable(
            "complete Clip input requires the original deferred preparation boundary",
        )),
    }
}

impl<R: ClipSourceResolver> ClipProcessorInputs<'_, R> {
    fn prepare_plan(
        &mut self,
        address: Address<'_>,
        input: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if let Address::Named(binding, _) | Address::Shared(binding, _) = address
            && matches!(
                binding.occurrence_id(),
                mondrian_effects::EffectProcessorOccurrenceId::VideoTransition(_)
            )
        {
            return self.resolve.prepare_transition_input_plan(address, input, admit, control);
        }
        let carried = control.input_scope::<PreparedTimelineClipInputPlan>();
        if control.has_input_scope() && carried.is_none() {
            return Err(unavailable("source scope has an unknown host type"));
        }
        let scope = carried.as_deref().or(self.scope);
        let placement = if let Some(scope) = scope {
            if !std::ptr::eq(self.program, scope.program.as_ref())
                || scope.evaluation != self.owner.evaluation
            {
                return self.resolve.prepare_rebound_input(scope, address, input, admit, control);
            }
            self.program
                .validate_clip_input_owner_at(
                    scope.placement,
                    &scope.bind(&self.owner.authority),
                    Some(scope.sequence_time),
                )
                .map_err(unavailable)?;
            scope.placement
        } else {
            self.placement
        };
        self.program.schedule().clip_content(placement).map_err(unavailable)?;
        let program = self.program.clip_effect_program(placement).map_err(unavailable)?;
        let named = matches!(address, Address::Named(..) | Address::Shared(..));
        let (capability, share) = match address {
            Address::Stage(stage) => (program.input_for_stage(stage), None),
            Address::Named(binding, _) | Address::Shared(binding, _) => {
                if binding.clock() != mondrian_effects::EffectProcessorInputClock::Clip {
                    return Err(unavailable("Clip image input has a foreign author clock"));
                }
                let slot = match address {
                    Address::Named(_, slot)
                    | Address::Shared(_, EffectProcessorSharedInput::Slot(slot)) => Some(slot),
                    _ => None,
                };
                let (source, producer) = slot
                    .map_or(
                        Ok((
                            mondrian_timeline::EffectImageInputSource::Upstream,
                            EffectProcessorSharedInput::Common,
                        )),
                        |slot| self.program.clip_named_image_source(placement, binding, slot),
                    )
                    .map_err(unavailable)?;
                let share = if matches!(address, Address::Named(..)) {
                    Some(SharedProducer {
                        scope: carried.clone().ok_or_else(|| {
                            unavailable("named Clip input has no original invocation scope")
                        })?,
                        input: producer,
                    })
                } else {
                    None
                };
                if let mondrian_timeline::EffectImageInputSource::ClipImage { clip_id } = source {
                    let consumer = scope.ok_or_else(|| {
                        unavailable("picture input has no original consumer scope")
                    })?;
                    return self.prepare_picture(consumer, clip_id, input, share, admit, control);
                }
                (program.input_for_named_processor(binding), share)
            }
        };
        let capability =
            capability.ok_or_else(|| unavailable("input has no original compiler provenance"))?;
        let graph = capability.evaluate(input.time).map_err(unavailable)?;
        if !graph.domain_plan().blockers.is_empty() {
            return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
        }
        let seed = self
            .program
            .temporal_frame_seed_on_grid(
                placement,
                input.time,
                self.owner.evaluation().position.time_base,
            )
            .map_err(unavailable)?;
        let request = EffectTemporalExecutionRequest::new(
            self.owner.generation(),
            self.owner.continuity(),
            input.time,
            input.frame_extent,
            input.sampling,
            input.region.pixel_roi(input.frame_extent, [0, 0])?,
            self.owner.cancellation().with_deadline(input.deadline),
        )
        .with_output_frame_seed(seed);
        let temporal = needs_time_expansion(&graph);
        // A shared recipe is requested again in its producer's actual format,
        // which can differ from the port's original requested format. Keep its
        // representation stable across that boundary. Static named images use
        // the complete-image path; legacy frame-only generators retain their
        // explicit fixed-window materialization contract in either format.
        if (named || input.format != coverage())
            && !graph.requires_source_image()
            && !graph.has_image_output_processors()
            && !temporal
        {
            return prepare_generated_frame(
                graph,
                input,
                control.invocation_reference_extent().unwrap_or(input.frame_extent),
                input.sampling,
                seed,
                scope,
                carried.as_ref(),
                share,
                admit,
            );
        }
        let complete = graph.has_image_output_processors()
            || input.format != coverage()
            || graph.domain_plan().requires_conversion()
            || (named && !temporal);
        if complete {
            if temporal {
                if input.format != coverage() {
                    return Err(mondrian_effects::EffectFloatFrameError::FormatMismatch {
                        expected: coverage(),
                        actual: input.format,
                    }
                    .into());
                }
                return Err(EffectTemporalExecutionError::UnsupportedTemporalShape {
                    reason: "complete Clip input needs time-expanded image execution",
                });
            }
            return prepare_complete(
                self.program,
                placement,
                scope,
                carried.as_ref(),
                graph,
                request,
                input,
                control.invocation_reference_extent().unwrap_or(input.frame_extent),
                None,
                share,
                &mut self.resolve,
                admit,
                control,
            );
        }
        let frozen = capability.prepare_time_program(&request, |time| {
            self.program.temporal_frame_seed_on_grid(
                placement,
                time,
                self.owner.evaluation().position.time_base,
            )
        })?;
        let prepared = if matches!(
            self.program
                .temporal_source_at(placement, placement.clip_time)
                .map_err(unavailable)?,
            TimelineTemporalSource::BasicTitle { .. }
        ) {
            processor_inputs::prepare_title_input(
                self.program,
                scope.ok_or_else(|| unavailable("title input has no original producer scope"))?,
                frozen,
                request,
                input,
                &mut self.resolve,
                admit,
                control,
            )?
        } else {
            let execution = frozen.bind_image_domain(&request)?;
            let batch = self
                .program
                .bind_temporal_sources(placement, execution, TemporalBatchRole::ProcessorInput)
                .map_err(unavailable)?;
            admit(batch.effect_demands().coverage_bytes())?;
            let frames = self.resolve.resolve(scope, &batch, admit, control)?;
            PreparedEffectProcessorInput::temporal(batch.execution, frames, [0, 0])
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if let Some(producer) = share {
            let image = prepared
                .image()
                .ok_or_else(|| unavailable("Upstream has no image declaration"))?;
            if !image.roi.is_empty() {
                drop(prepared);
                return PreparedEffectProcessorInput::from_work(
                    SharedRegion {
                        producer,
                        full: EffectProcessorInputImage {
                            roi: image.extent.full_frame_roi(),
                            ..image
                        },
                        image,
                        seed,
                    },
                    admit,
                )
                .map(Into::into);
            }
        }
        Ok(prepared.into())
    }
}

pub(super) fn needs_time_expansion(graph: &CompiledEffectGraph) -> bool {
    graph_requires_temporal(graph)
        || graph.graph().nodes.iter().any(|node| {
            matches!(
                node.kind,
                mondrian_effects::EffectGraphNodeKind::UnaryEffect {
                    op: mondrian_effects::EffectRenderOp::TemporalFrameBlend { .. },
                    ..
                }
            )
        })
}

impl<R: ClipSourceResolver> EffectProcessorInputService for ClipProcessorInputs<'_, R> {
    fn prepare_input(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        ready(self.prepare_plan(Address::Stage(stage), request, admit, control)?)
    }
    fn prepare_input_plan(
        &mut self,
        stage: &CompiledEffectStageBinding,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_plan(Address::Stage(stage), request, admit, control)
    }
    fn prepare_named_input(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        ready(self.prepare_plan(Address::Named(binding, slot), request, admit, control)?)
    }
    fn prepare_named_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        slot: u16,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_plan(Address::Named(binding, slot), request, admit, control)
    }
    fn prepare_shared_input_plan(
        &mut self,
        binding: &EffectProcessorNamedInputBinding,
        source: EffectProcessorSharedInput,
        request: EffectProcessorInputRequest,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        self.prepare_plan(Address::Shared(binding, source), request, admit, control)
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_generated_frame(
    graph: Arc<CompiledEffectGraph>,
    input: EffectProcessorInputRequest,
    extent: EffectFrameExtent,
    sampling: mondrian_core::ImageSampling,
    seed: i64,
    scope: Option<&PreparedTimelineClipInputPlan>,
    carried: Option<&Arc<PreparedTimelineClipInputPlan>>,
    share: Option<SharedProducer>,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
    // A legacy frame producer is explicitly staged in the requested fixed
    // window/format. This is not an inference of its negotiated image layout.
    // Pixel publication must still satisfy that exact materialization contract.
    let support = EffectImageSupport::rectangular_raster(extent, [0, 0], extent, sampling)
        .map_err(unavailable)?;
    let layout = EffectFloatImageLayout::new(Some((extent, [0, 0])), input.format, sampling)?
        .with_support(support)
        .map_err(unavailable)?;
    let roi = input.region.pixel_roi(extent, [0, 0])?;
    if roi.is_empty() {
        return PreparedEffectProcessorInput::from_producer_layout(layout, input, seed, admit)
            .map(Into::into);
    }
    let full = EffectProcessorInputImage {
        time: input.time,
        extent,
        origin: [0, 0],
        sampling,
        format: input.format,
        support: EffectProcessorInputSupport::Producer(support),
        roi: extent.full_frame_roi(),
    };
    if let Some(producer) = share {
        return PreparedEffectProcessorInput::from_work(
            SharedRegion {
                producer,
                full,
                image: EffectProcessorInputImage { roi, ..full },
                seed,
            },
            admit,
        )
        .map(Into::into);
    }
    let scope_bytes = if carried.is_none() && scope.is_some() {
        std::mem::size_of::<PreparedTimelineClipInputPlan>() + 2 * std::mem::size_of::<usize>()
    } else {
        0
    };
    admit(scope_bytes)?;
    let scope = carried.cloned().or_else(|| scope.map(|scope| Arc::new(scope.clone())));
    PreparedEffectProcessorInput::from_work(
        GeneratedFrame { graph, full, input, seed, scope, scope_bytes },
        admit,
    )
    .map(Into::into)
}

struct GeneratedFrame {
    graph: Arc<CompiledEffectGraph>,
    full: EffectProcessorInputImage,
    input: EffectProcessorInputRequest,
    seed: i64,
    scope: Option<Arc<PreparedTimelineClipInputPlan>>,
    scope_bytes: usize,
}

impl EffectProcessorInputWork for GeneratedFrame {
    fn image(&self) -> EffectProcessorInputImage {
        EffectProcessorInputImage {
            roi: self
                .input
                .region
                .pixel_roi(self.full.extent, self.full.origin)
                .expect("prepared region"),
            ..self.full
        }
    }
    fn retained_source_bytes(&self) -> usize {
        self.scope_bytes
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        let mut run = |control: &mut EffectProcessorControl<'_>| {
            let frame = resources
                .generate_compiled_input_f32(
                    self.full.extent,
                    self.full.format,
                    self.full.sampling,
                    &self.graph,
                    self.seed,
                    held,
                    control,
                )
                .map_err(float_error)?;
            if frame.format() != self.full.format {
                return Err(mondrian_effects::EffectFloatFrameError::FormatMismatch {
                    expected: self.full.format,
                    actual: frame.format(),
                }
                .into());
            }
            let EffectProcessorInputSupport::Producer(support) = self.full.support else {
                unreachable!("host-owned staging support")
            };
            let image = mondrian_effects::EffectFloatImage::from_frame(frame, self.full.origin)?
                .with_support(support)
                .map_err(unavailable)?;
            let prepared = PreparedEffectProcessorInput::from_producer_image(
                image,
                self.input,
                self.seed,
                &mut |n| {
                    let total = held
                        .checked_add(n)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    resources.acquire_transient(total).map_err(|e| {
                        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                            required_bytes: e.required_bytes,
                            budget_bytes: e.available_bytes,
                        }
                    })
                },
            )?;
            prepared.execute(resources, held, control)
        };
        if let Some(scope) = &self.scope {
            control.with_input_scope(scope.clone(), run)
        } else {
            run(control)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_complete(
    program: &PreparedVisualProgram,
    placement: TimelineClipExecutionRef,
    scope: Option<&PreparedTimelineClipInputPlan>,
    carried: Option<&Arc<PreparedTimelineClipInputPlan>>,
    graph: Arc<CompiledEffectGraph>,
    request: EffectTemporalExecutionRequest,
    input: EffectProcessorInputRequest,
    reference_extent: EffectFrameExtent,
    picture_grid: Option<PictureGrid>,
    share: Option<SharedProducer>,
    resolve: &mut impl ClipSourceResolver,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
    let mut nominal = scope
        .and_then(|scope| scope.title_domain)
        .map_or_else(|| reference_extent, |domain| domain.image.extent());
    let mut source = None;
    let mut layout = None;
    // A directly addressable completed output owns its actual pixels and
    // layout. Reopening its raw Source here could evict that very image from
    // the waiting invocation's bank before the lookup.
    let needs_source = graph.requires_source_image()
        && !(share.is_none() && picture_grid.is_none() && graph.has_ordered_image_output());
    if needs_source
        && matches!(
            program.schedule().clip_content(placement).map_err(unavailable)?,
            mondrian_core::timeline_data::ClipContent::AdjustmentLayer { .. }
        )
    {
        let scope = carried.ok_or_else(|| unavailable("Adjustment input has no original scope"))?;
        let view = control
            .input_scope_raster(scope)
            .ok_or_else(|| unavailable("Adjustment input has no borrowed pass raster"))?;
        if view.extent() != scope.frame_extent {
            return Err(unavailable(
                "Adjustment pass raster changed its frozen canvas",
            ));
        }
        layout = Some(raster_layout(
            view.extent(),
            view.format(),
            view.sampling(),
        )?);
        if share.is_none() && !metadata(input.region) {
            source = Some(if input.time == placement.clip_time {
                CompleteSource::PassRaster
            } else {
                let time = program
                    .schedule()
                    .clip_to_sequence_time(placement, input.time)
                    .map_err(unavailable)?;
                let image = EffectProcessorInputImage {
                    time,
                    extent: view.extent(),
                    sampling: view.sampling(),
                    format: view.format(),
                    support: EffectProcessorInputSupport::Raster,
                    roi: view.extent().full_frame_roi(),
                    origin: [0, 0],
                };
                let work = resolve.prepare_adjustment_backdrop(
                    scope,
                    image,
                    input.deadline,
                    admit,
                    control,
                )?;
                if work.image() != Some(image) {
                    return Err(unavailable("historical backdrop changed its frozen image"));
                }
                CompleteSource::Producer(work)
            });
        }
    } else if needs_source {
        // The calling occurrence can already be on the changed output of the
        // prefix. Use the original source's raster for a raw Source demand.
        let current_source = resolve.current_source_raster(scope, input.time);
        if let Some((extent, _)) = current_source
            && scope.and_then(|scope| scope.title_domain).is_none()
        {
            nominal = extent;
        }
        let mut origin = [0; 2];
        let mut extent = nominal;
        let mut sampling = current_source.map_or(request.sampling(), |(_, sampling)| sampling);
        let source_time = request.output_time();
        let mut selected = scope.cloned();
        let mut title_domain = None;
        if matches!(
            program.temporal_source_at(placement, source_time).map_err(unavailable)?,
            TimelineTemporalSource::BasicTitle { .. }
        ) {
            let scope = scope.ok_or_else(|| {
                unavailable("complete title input has no original producer scope")
            })?;
            let anchor = scope
                .title_domain
                .ok_or_else(|| unavailable("complete title input lost its original image plane"))?;
            let (domain, _) = processor_inputs::title_source_domain(
                program,
                scope,
                &[source_time],
                resolve,
                input.deadline,
                admit,
                control,
            )?;
            for (axis, value) in origin.iter_mut().enumerate() {
                *value = i32::try_from(
                    i64::from(domain.image.origin()[axis]) - i64::from(anchor.image.origin()[axis]),
                )
                .map_err(|_| unavailable("title origin overflows its original reference"))?;
            }
            extent = domain.image.extent();
            sampling = domain.image.sampling();
            selected = Some(scope.clone().with_title_image_domain(domain).map_err(unavailable)?);
            title_domain = Some(domain);
        }
        let raw_request = EffectTemporalExecutionRequest::new(
            request.generation(),
            request.continuity(),
            source_time,
            extent,
            sampling,
            extent.full_frame_roi(),
            request.cancellation().clone(),
        )
        .with_output_frame_seed(request.output_frame_seed());
        let identity = identity_compiled_effect_graph()
            .ok_or_else(|| unavailable("raw Source graph is unavailable"))?;
        let raw = PreparedEffectTemporalExecution::from_compiled(identity, &raw_request)?;
        let mut batch = program
            .bind_temporal_sources(placement, raw, TemporalBatchRole::RawSourceTransfer)
            .map_err(unavailable)?;
        batch.title_domain = title_domain;
        if let Some(prepared) = resolve.prepare_source(selected.as_ref(), &batch, admit, control)? {
            let image = prepared.image().ok_or_else(|| unavailable("raw producer is absent"))?;
            if image.time != source_time || image.roi != image.extent.full_frame_roi() {
                return Err(unavailable(
                    "raw producer changed its logical time or full-raster demand",
                ));
            }
            let support = match image.support {
                EffectProcessorInputSupport::Producer(support) => support,
                EffectProcessorInputSupport::Raster => EffectImageSupport::rectangular_raster(
                    image.extent,
                    image.origin,
                    nominal,
                    image.sampling,
                )
                .map_err(unavailable)?,
            };
            layout = Some(
                EffectFloatImageLayout::new(
                    Some((image.extent, image.origin)),
                    image.format,
                    image.sampling,
                )?
                .with_support(support)
                .map_err(unavailable)?,
            );
            if share.is_none() && !metadata(input.region) {
                source = Some(CompleteSource::Producer(prepared));
            }
        } else {
            layout = Some(
                EffectFloatImageLayout::new(Some((extent, origin)), coverage(), sampling)?
                    .with_support(
                        EffectImageSupport::rectangular_raster(extent, origin, nominal, sampling)
                            .map_err(unavailable)?,
                    )
                    .map_err(unavailable)?,
            );
            if share.is_none() && !metadata(input.region) {
                source = Some(
                    if let Some(frame) =
                        resolve.retain_current_source(selected.as_ref(), &batch, admit, control)?
                    {
                        CompleteSource::Working(frame)
                    } else {
                        admit(batch.effect_demands().coverage_bytes())?;
                        let frames = resolve.resolve(selected.as_ref(), &batch, admit, control)?;
                        let mut frames = frames.into_frames();
                        let (_, tile) = frames
                            .next()
                            .ok_or_else(|| unavailable("raw Source has no proved frame"))?;
                        if frames.next().is_some()
                            || tile.time() != source_time
                            || tile.frame_extent() != extent
                            || tile.roi() != extent.full_frame_roi()
                            || tile.sampling() != sampling
                            || tile.format() != coverage()
                        {
                            return Err(unavailable(
                                "raw Source changed its frozen full-raster request",
                            ));
                        }
                        CompleteSource::Raster(tile)
                    },
                );
            }
        }
    }
    let source_bytes = source.as_ref().map_or(0, CompleteSource::retained_bytes);
    let scope_bytes = if carried.is_none() && scope.is_some() {
        std::mem::size_of::<PreparedTimelineClipInputPlan>() + 2 * std::mem::size_of::<usize>()
    } else {
        0
    };
    admit(
        source_bytes
            .checked_add(scope_bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
    )?;
    let scope = carried.cloned().or_else(|| scope.map(|scope| Arc::new(scope.clone())));
    EffectProcessorInputPreparation::deferred(
        CompletePrefix {
            graph,
            source,
            layout,
            nominal,
            nominal_sampling: request.sampling(),
            input,
            seed: request.output_frame_seed(),
            scope,
            scope_bytes,
            picture_grid,
            share,
        },
        admit,
    )
}

fn metadata(region: EffectProcessorInputRegion) -> bool {
    matches!(region, EffectProcessorInputRegion::PixelBounds { min, max } if min[0] == max[0] || min[1] == max[1])
}

// This value lives inside the single admitted CompletePrefix allocation. Keep
// original prepared work inline rather than allocating another owner box.
#[allow(clippy::large_enum_variant)]
enum CompleteSource {
    PassRaster,
    Raster(EffectFrameTileF32),
    Working(crate::CpuColorFrame),
    Producer(PreparedEffectProcessorInput),
}

impl CompleteSource {
    fn retained_bytes(&self) -> usize {
        match self {
            // Already live in the enclosing Adjustment pass. The prepared
            // work carries its scope and layout, without owning another raster.
            Self::PassRaster => 0,
            Self::Raster(tile) => tile.retained_bytes().saturating_add(
                std::mem::size_of::<Vec<[f32; 4]>>() + 2 * std::mem::size_of::<usize>(),
            ),
            Self::Working(frame) => frame.retained_working_bytes(),
            Self::Producer(input) => input.retained_source_bytes(),
        }
    }
}

struct CompletePrefix {
    graph: Arc<CompiledEffectGraph>,
    source: Option<CompleteSource>,
    layout: Option<EffectFloatImageLayout>,
    nominal: EffectFrameExtent,
    nominal_sampling: mondrian_core::ImageSampling,
    input: EffectProcessorInputRequest,
    seed: i64,
    scope: Option<Arc<PreparedTimelineClipInputPlan>>,
    scope_bytes: usize,
    picture_grid: Option<PictureGrid>,
    share: Option<SharedProducer>,
}

impl EffectProcessorInputPreparationWork for CompletePrefix {
    fn retained_source_bytes(&self) -> usize {
        self.scope_bytes
            .saturating_add(self.source.as_ref().map_or(0, CompleteSource::retained_bytes))
    }
    fn prepare(
        mut self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let mut run = |control: &mut EffectProcessorControl<'_>| {
            let held = context.held_bytes();
            let format = self.layout.map_or(self.input.format, |layout| layout.format());
            let sampling = self.layout.map_or(self.nominal_sampling, |layout| layout.sampling());
            if metadata(self.input.region) || self.share.is_some() {
                let layout = context
                    .resources()
                    .query_compiled_input_image_layout_f32(
                        self.layout,
                        self.nominal,
                        format,
                        sampling,
                        &self.graph,
                        self.seed,
                        held,
                        control,
                    )
                    .map_err(float_error)?;
                let layout = if let Some(grid) = self.picture_grid {
                    grid.layout(layout)?
                } else {
                    layout
                };
                return prepare_complete_layout(
                    layout,
                    self.input,
                    self.seed,
                    self.share.as_ref(),
                    &mut |n| context.admit(n),
                );
            }
            let mut source_extra = 0;
            let source = match self.source.take() {
                Some(CompleteSource::Producer(prepared)) => {
                    let declared =
                        prepared.image().ok_or_else(|| unavailable("raw producer is absent"))?;
                    let caller = held
                        .checked_sub(prepared.retained_source_bytes())
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    let tile = prepared.execute(context.resources(), caller, control)?;
                    if tile.time() != declared.time
                        || tile.frame_extent() != declared.extent
                        || tile.sampling() != declared.sampling
                        || tile.format() != declared.format
                        || tile.roi() != declared.roi
                    {
                        return Err(unavailable(
                            "raw producer pixels changed their frozen declaration",
                        ));
                    }
                    source_extra = tile
                        .retained_bytes()
                        .checked_add(
                            std::mem::size_of::<Vec<[f32; 4]>>() + 2 * std::mem::size_of::<usize>(),
                        )
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    // Frozen preparation remains inside this context's envelope;
                    // the new child result coexists with the prefix output.
                    context.admit(source_extra)?;
                    Some(CompleteSource::Raster(tile))
                }
                source => source,
            };
            let held = context.held_bytes();
            let coverage = if self.picture_grid.is_none_or(|grid| grid.matches_sampling(sampling)) {
                self.input.region
            } else {
                EffectProcessorInputRegion::FullFrame
            };
            let image = if let Some(source) = &source {
                let layout = self.layout.expect("raw source has a layout");
                let view = match source {
                    CompleteSource::PassRaster => {
                        let scope = self.scope.as_ref().expect("prepared Adjustment scope");
                        control.input_scope_raster(scope).ok_or_else(|| {
                            unavailable("Adjustment input outlived its original pass raster")
                        })?
                    }
                    CompleteSource::Raster(source) => EffectFloatFrameView::new(
                        source.frame_extent(),
                        source.format(),
                        source.sampling(),
                        source.pixels(),
                    ),
                    CompleteSource::Working(frame) => {
                        let frame = frame.rgba_f32();
                        EffectFloatFrameView::new(
                            EffectFrameExtent::new(frame.width, frame.height),
                            layout.format(),
                            frame.sampling,
                            &frame.data,
                        )
                    }
                    CompleteSource::Producer(_) => unreachable!("producer was materialized"),
                };
                context.resources().execute_compiled_input_image_from_raster_f32(
                    view,
                    layout,
                    self.nominal,
                    &self.graph,
                    self.seed,
                    coverage,
                    held,
                    control,
                )
            } else {
                context.resources().execute_compiled_input_image_coverage_f32(
                    None,
                    self.nominal,
                    format,
                    sampling,
                    &self.graph,
                    self.seed,
                    coverage,
                    held,
                    control,
                )
            }
            .map_err(float_error)?;
            let mut admit = |bytes| {
                context.admit(
                    source_extra
                        .checked_add(bytes)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            };
            match image {
                EffectFloatImageOutput::Region(region) => {
                    region.prepare_input(self.input, self.seed, &mut admit)
                }
                EffectFloatImageOutput::Complete(image) => {
                    if let Some(grid) = self.picture_grid {
                        grid.prepare_input(image, self.input, self.seed, &mut admit, control)
                    } else {
                        PreparedEffectProcessorInput::from_producer_image(
                            image, self.input, self.seed, &mut admit,
                        )
                    }
                }
            }
        };
        if let Some(scope) = &self.scope {
            control.with_input_scope(scope.clone(), run)
        } else {
            run(control)
        }
    }
}

fn prepare_complete_layout(
    layout: EffectFloatImageLayout,
    input: EffectProcessorInputRequest,
    seed: i64,
    share: Option<&SharedProducer>,
    admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
    let (extent, origin) = layout.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
    let roi = input.region.pixel_roi(extent, origin)?;
    if roi.is_empty() {
        return PreparedEffectProcessorInput::from_producer_layout(layout, input, seed, admit);
    }
    let producer = share.ok_or_else(|| unavailable("image layout cannot supply pixels"))?;
    let full = EffectProcessorInputImage {
        time: input.time,
        extent,
        origin,
        format: layout.format(),
        sampling: layout.sampling(),
        support: EffectProcessorInputSupport::Producer(
            layout
                .support()
                .ok_or_else(|| unavailable("Clip input has no exact producer support"))?,
        ),
        roi: extent.full_frame_roi(),
    };
    PreparedEffectProcessorInput::from_work(
        SharedRegion {
            producer: producer.clone(),
            full,
            image: EffectProcessorInputImage { roi, ..full },
            seed,
        },
        admit,
    )
}

struct SharedRegion {
    producer: SharedProducer,
    full: EffectProcessorInputImage,
    image: EffectProcessorInputImage,
    seed: i64,
}

impl EffectProcessorInputWork for SharedRegion {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        0
    }
    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        resources.with_shared_input_f32(
            &self.producer.scope,
            self.producer.input,
            self.full,
            held,
            control,
            |full, resources, control| {
                let roi = self.image.roi;
                let length = (roi.width() as usize)
                    .checked_mul(roi.height() as usize)
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                let owner = std::mem::size_of::<Vec<[f32; 4]>>() + 2 * std::mem::size_of::<usize>();
                let mut admit = |count: usize| {
                    let bytes = count
                        .checked_mul(std::mem::size_of::<[f32; 4]>())
                        .and_then(|n| n.checked_add(owner))
                        .and_then(|n| n.checked_add(held))
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                    resources.acquire_transient(bytes).map_err(|e| {
                        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                            required_bytes: e.required_bytes,
                            budget_bytes: e.available_bytes,
                        }
                    })
                };
                admit(length)?;
                let mut pixels = Vec::new();
                pixels
                    .try_reserve_exact(length)
                    .map_err(|_| unavailable("shared Clip region allocation failed"))?;
                admit(pixels.capacity())?;
                for y in roi.y()..roi.y() + roi.height() {
                    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                    let first = y as usize * full.extent().width() as usize + roi.x() as usize;
                    pixels.extend_from_slice(&full.pixels()[first..first + roi.width() as usize]);
                }
                Ok(EffectFrameTileF32::new_with_format(
                    self.image.time,
                    self.image.extent,
                    self.image.sampling,
                    roi,
                    self.seed,
                    self.image.format,
                    pixels,
                )?)
            },
        )
    }
}

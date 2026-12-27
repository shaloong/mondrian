//! Complete pre-placement pictures bound to the original dispatched frame.
use super::*;
use crate::{
    prepared_visual_frame_closure::nested_visual_position, PreparedVisualChildCanvasPolicy,
    PreparedVisualFrameSourceContext, TimelineCompositeInputSource,
    TimelineRenderPlanElement as Element,
};
use mondrian_core::{ClipId, Resolution, SequenceId};
use mondrian_effects::{EffectFloatFrame, EffectFloatImage};

impl<R: ClipSourceResolver> ClipProcessorInputs<'_, R> {
    pub(super) fn prepare_picture(
        &mut self,
        consumer: &PreparedTimelineClipInputPlan,
        clip_id: ClipId,
        input: EffectProcessorInputRequest,
        share: Option<SharedProducer>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectProcessorInputPreparation, EffectTemporalExecutionError> {
        let program = consumer.program();
        let owner = consumer.bind(&self.owner.authority);
        let schedule = program.schedule();
        let sequence_time = schedule
            .clip_to_sequence_time(consumer.placement, input.time)
            .map_err(unavailable)?;
        let placement =
            schedule.picture_clip_placement(clip_id, sequence_time).map_err(unavailable)?;
        let grid = owner.evaluation().position.time_base;
        let seed = program
            .temporal_frame_seed_on_grid(placement, placement.clip_time, grid)
            .map_err(unavailable)?;
        let element = crate::timeline_render_plan::evaluate_clip_image(
            program,
            placement,
            sequence_time,
            seed,
        )
        .map_err(unavailable)?;
        let graph = match &element {
            Element::SolidColor(source) => &source.effect_graph,
            Element::Media(source) => &source.effect_graph,
            Element::BasicTitle(source) => &source.effect_graph,
            Element::NestedSequence(source) => &source.effect_graph,
            _ => {
                return Err(unavailable(
                    "named picture lost its original Clip image graph",
                ))
            }
        }
        .clone();
        if !graph.domain_plan().blockers.is_empty() {
            return Err(EffectTemporalExecutionError::ColorDomainUnsupported);
        }
        let temporal = needs_time_expansion(&graph);
        let mut plan = program
            .clip_processor_input_plan_at(placement, &owner, sequence_time)
            .map_err(unavailable)?;
        if let Some(context) = consumer.source_context() {
            plan = plan.with_source_context(context.clone());
        }
        let canvas = plan.frame_extent;
        let resolution = Resolution { width: canvas.width(), height: canvas.height() };
        let sampling = plan
            .materialization_contract()
            .image_sampling(resolution)
            .map_err(unavailable)?;
        let grid = PictureGrid::for_request(input, control);
        if matches!(element, Element::SolidColor(_)) && !temporal {
            if !graph.requires_source_image()
                && !graph.has_image_output_processors()
                && sampling.render_scale() == input.sampling.render_scale()
            {
                return prepare_generated_frame(
                    graph,
                    input,
                    canvas,
                    sampling,
                    seed,
                    Some(&plan),
                    None,
                    share,
                    admit,
                );
            }
            let request = EffectTemporalExecutionRequest::new(
                owner.generation(),
                owner.continuity(),
                placement.clip_time,
                canvas,
                sampling,
                canvas.full_frame_roi(),
                owner.cancellation().with_deadline(input.deadline),
            )
            .with_output_frame_seed(seed);
            return prepare_complete(
                program,
                placement,
                Some(&plan),
                None,
                graph,
                request,
                input,
                canvas,
                Some(grid),
                share,
                &mut self.resolve,
                admit,
                control,
            );
        }

        let scope_bytes =
            std::mem::size_of::<PreparedTimelineClipInputPlan>() + 2 * std::mem::size_of::<usize>();
        admit(scope_bytes)?;
        let mut plan = Arc::new(plan);
        let read_pixels = share.is_none() && !metadata(input.region);
        let (layout, source) = if let Element::BasicTitle(title) = &element
            && !temporal
            && !read_pixels
        {
            let geometry = self.resolve.title_metadata(
                &plan,
                &title.title,
                resolution,
                input.deadline,
                control,
            )?;
            let plan_with_crop = plan
                .as_ref()
                .clone()
                .with_title_metadata(geometry, resolution)
                .map_err(unavailable)?;
            let image = plan_with_crop.title_domain.expect("proved title crop").image;
            let layout = raster_layout(image.extent(), coverage(), image.sampling())?;
            // The source scope is newly allocated and still unique.
            *Arc::get_mut(&mut plan).expect("unique picture scope") = plan_with_crop;
            (layout, None)
        } else {
            let with_scope = &mut |bytes: usize| {
                admit(
                    scope_bytes
                        .checked_add(bytes)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            };
            let (source, working_space) = self.resolve.prepare_picture_source(
                &plan,
                &element,
                read_pixels,
                input.deadline,
                with_scope,
                control,
            )?;
            let raw_source = match source {
                TimelinePictureSource::Raw(source) if !temporal => source,
                TimelinePictureSource::Temporal { layout, seed, work } if temporal => {
                    drop(plan);
                    if !read_pixels {
                        drop(work);
                        return prepare_complete_layout(
                            grid.layout(layout)?,
                            input,
                            seed,
                            share.as_ref(),
                            admit,
                        )
                        .map(Into::into);
                    }
                    let work = *work
                        .ok_or_else(|| unavailable("temporal picture has no admitted work"))?;
                    return EffectProcessorInputPreparation::deferred(
                        TemporalPicture { work, layout, grid, input, seed },
                        admit,
                    );
                }
                _ => return Err(unavailable("picture producer changed its execution shape")),
            };
            match raw_source {
                TimelineCompositeInputSource::Pixels {
                    placement: source_placement,
                    frame,
                    processor_input_plan,
                    ..
                } if source_placement == placement => {
                    let raw = frame.rgba_f32();
                    if raw.color_space != working_space {
                        return Err(unavailable(
                            "named picture changed its original working space",
                        ));
                    }
                    let format = EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        raw.alpha,
                    );
                    let layout = raster_layout(
                        EffectFrameExtent::new(raw.width, raw.height),
                        format,
                        raw.sampling,
                    )?;
                    if let Some(scoped) = processor_input_plan {
                        if !scoped.shares_source_origin(&plan) {
                            return Err(unavailable("named picture changed its frozen scope"));
                        }
                        plan = scoped;
                    }
                    (
                        layout,
                        read_pixels.then_some(CompleteSource::Working(frame)),
                    )
                }
                source @ TimelineCompositeInputSource::Deferred {
                    placement: source_placement,
                    ..
                } if source_placement == placement => {
                    let raw = source.into_raw_processor_input(
                        placement.clip_time,
                        seed,
                        working_space,
                        with_scope,
                    )?;
                    let image =
                        raw.image().ok_or_else(|| unavailable("child picture is absent"))?;
                    let support = match image.support {
                        EffectProcessorInputSupport::Producer(support) => support,
                        EffectProcessorInputSupport::Raster => {
                            EffectImageSupport::rectangular_raster(
                                image.extent,
                                image.origin,
                                image.extent,
                                image.sampling,
                            )
                            .map_err(unavailable)?
                        }
                    };
                    let layout = EffectFloatImageLayout::new(
                        Some((image.extent, image.origin)),
                        image.format,
                        image.sampling,
                    )?
                    .with_support(support)
                    .map_err(unavailable)?;
                    (layout, read_pixels.then_some(CompleteSource::Producer(raw)))
                }
                _ => {
                    return Err(unavailable(
                        "named picture changed its original raw producer",
                    ))
                }
            }
        };
        let nominal = layout.raster().map_or(canvas, |(extent, _)| extent);
        let held = source
            .as_ref()
            .map_or(0, CompleteSource::retained_bytes)
            .checked_add(scope_bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(held)?;
        EffectProcessorInputPreparation::deferred(
            CompletePrefix {
                graph,
                source,
                layout: Some(layout),
                nominal,
                nominal_sampling: layout.sampling(),
                input,
                seed,
                scope: Some(plan),
                scope_bytes,
                picture_grid: Some(grid),
                share,
            },
            admit,
        )
    }
}

impl PreparedTimelineClipInputPlan {
    /// Bind a temporal child picture to the original child's canvas before
    /// sampling any pixels. A source callback freezes the exact child work.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_temporal_nested_picture(
        self: &Arc<Self>,
        nested: &TimelineNestedSequencePlan,
        parent: &PreparedVisualFrameSourceContext,
        policy: PreparedVisualChildCanvasPolicy,
        resolve_program: impl FnOnce(SequenceId) -> Result<Option<Arc<PreparedVisualProgram>>, String>,
        authority: &TimelineFrameExecutionAuthority,
        deadline: std::time::Instant,
        read_pixels: bool,
        resolve: &mut impl FnMut(
            &TimelineTemporalSourceDemand,
            &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            &mut EffectProcessorControl<'_>,
        )
            -> Result<TimelineCompositeInputSource, EffectTemporalExecutionError>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<TimelinePictureSource>, EffectTemporalExecutionError> {
        if !needs_time_expansion(&nested.effect_graph) {
            return Ok(None);
        }
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if nested.placement != self.placement
            || !self.belongs_to_frame(parent.program(), parent.execution_request())
        {
            return Err(unavailable("nested picture changed its original Clip"));
        }
        let authority = TimelineFrameExecutionAuthority::new(
            authority.generation(),
            authority.continuity(),
            authority.cancellation().with_deadline(deadline),
        );
        let owner = self.bind(&authority);
        let grid = owner.evaluation().position.time_base;
        let (frozen, request) = FrozenTimelineTemporalInput::prepare(
            self.program(),
            nested.placement,
            nested.frame_seed,
            &owner,
            grid,
            None,
        )
        .map_err(unavailable)?;
        let bind = |domain| {
            frozen
                .bind_complete_raster(nested.placement, nested.frame_seed, &owner, domain)
                .map_err(unavailable)
        };
        let working_space = parent.color_context().working_color_space();
        if frozen.sources.is_empty() {
            let batch = bind((request.frame_extent(), request.sampling()))?;
            let frames = if read_pixels {
                Some(self.prepare_available_sources(&batch, None, working_space, admit, control)?)
            } else {
                None
            };
            return batch.prepare_named_picture(self, frames, admit).map(Some);
        }
        let child = resolve_program(nested.sequence_id)
            .map_err(unavailable)?
            .filter(|program| program.sequence_id() == nested.sequence_id)
            .ok_or_else(|| unavailable("nested picture has no original child Program"))?;
        let batch = bind(policy.child_image_domain(&child).map_err(unavailable)?)?;
        let child_color = child
            .nested_render_color_context(parent.color_context(), nested.color_processing)
            .map_err(unavailable)?;
        let fields = grid != self.program().evaluation_time_base();
        let child_time = |demand: &TimelineTemporalSourceDemand| {
            let TimelineTemporalSource::NestedSequence {
                sequence_id,
                source_sample,
                color_processing,
            } = demand.source
            else {
                return Err(unavailable("named child has a foreign temporal source"));
            };
            if sequence_id != child.sequence_id() || color_processing != nested.color_processing {
                return Err(unavailable("named child changed its frozen definition"));
            }
            let position =
                nested_visual_position(source_sample, child.evaluation_time_base(), fields)
                    .map_err(unavailable)?;
            if position.frame < 0 {
                return Err(unavailable("named child sample precedes its first frame"));
            }
            TimelineTime::from_frame_position(position).map_err(unavailable)
        };
        batch
            .prepare_named_picture_with_work(self, admit, |batch, admit| {
                if !read_pixels {
                    for demand in batch.source_demands() {
                        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                        child_time(demand)?;
                    }
                    return Ok(None);
                }
                let author_resolution = child.materialization_contract().author_resolution();
                let scope_bytes = std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>();
                batch
                    .prepare_nested_work(
                        self,
                        working_space,
                        scope_bytes,
                        &mut |demand, admit, control| {
                            let time = child_time(demand)?;
                            let source = resolve(demand, admit, control)?;
                            source.validate_sampled_child(
                                demand,
                                self,
                                time,
                                author_resolution,
                                &child_color,
                            )?;
                            Ok(source)
                        },
                        admit,
                        control,
                    )
                    .map(Some)
            })
            .map(Some)
    }
}

impl TimelineTemporalDemandBatch {
    /// Preserve the actual raster of a complete temporal picture. Only pixel
    /// requests retain the admitted source tiles and original scope.
    pub fn prepare_named_picture(
        self,
        scope: &Arc<PreparedTimelineClipInputPlan>,
        frames: Option<PreparedTemporalFrameSet>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<TimelinePictureSource, EffectTemporalExecutionError> {
        self.prepare_named_picture_with_work(scope, admit, |batch, admit| {
            let Some(frames) = frames else {
                return Ok(None);
            };
            let scope = if let Some(domain) = batch.title_image_domain() {
                let backing = std::mem::size_of::<PreparedTimelineClipInputPlan>()
                    + 2 * std::mem::size_of::<usize>();
                admit(
                    frames
                        .retained_coverage_bytes()
                        .checked_add(backing)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )?;
                Arc::new(
                    scope.as_ref().clone().with_title_image_domain(domain).map_err(unavailable)?,
                )
            } else {
                scope.clone()
            };
            batch.prepare_scoped_work(frames, scope, [0, 0], admit).map(Some)
        })
    }

    fn prepare_named_picture_with_work(
        self,
        scope: &Arc<PreparedTimelineClipInputPlan>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        prepare: impl FnOnce(
            Self,
            &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        ) -> Result<
            Option<PreparedEffectProcessorInput>,
            EffectTemporalExecutionError,
        >,
    ) -> Result<TimelinePictureSource, EffectTemporalExecutionError> {
        let request = self.execution_request();
        let extent = request.frame_extent();
        if !self.is_complete_clip() || request.output_roi() != extent.full_frame_roi() {
            return Err(unavailable(
                "temporal picture requires its complete Clip batch",
            ));
        }
        scope.validate_source_demands(&self)?;
        let layout = raster_layout(extent, coverage(), request.sampling())?;
        let seed = request.output_frame_seed();
        let work = if let Some(work) = prepare(self, admit)? {
            admit(
                work.retained_source_bytes()
                    .checked_add(std::mem::size_of::<PreparedEffectProcessorInput>())
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )?;
            Some(Box::new(work))
        } else {
            None
        };
        Ok(TimelinePictureSource::Temporal { layout, seed, work })
    }
}

struct TemporalPicture {
    work: PreparedEffectProcessorInput,
    layout: EffectFloatImageLayout,
    grid: PictureGrid,
    input: EffectProcessorInputRequest,
    seed: i64,
}

impl EffectProcessorInputPreparationWork for TemporalPicture {
    fn retained_source_bytes(&self) -> usize {
        self.work.retained_source_bytes()
    }

    fn prepare(
        self: Box<Self>,
        context: &mut EffectProcessorInputPreparationContext<'_, '_>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let declared =
            self.work.image().ok_or_else(|| unavailable("temporal picture is absent"))?;
        if self.layout.raster() != Some((declared.extent, declared.origin))
            || self.layout.format() != declared.format
            || self.layout.sampling() != declared.sampling
        {
            return Err(unavailable("temporal picture work has a different raster"));
        }
        let caller = context
            .held_bytes()
            .checked_sub(self.work.retained_source_bytes())
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let tile = self.work.execute(context.resources(), caller, control)?;
        if tile.time() != declared.time
            || tile.frame_extent() != declared.extent
            || tile.sampling() != declared.sampling
            || tile.format() != declared.format
            || tile.roi() != declared.roi
        {
            return Err(unavailable("temporal picture changed its frozen image"));
        }
        context.admit(tile.retained_bytes())?;
        let pixels = tile
            .try_into_pixels()
            .map_err(|_| unavailable("temporal picture shares its output allocation"))?;
        let frame = EffectFloatFrame::from_pixels_controlled::<EffectTemporalExecutionError>(
            declared.extent,
            declared.format,
            declared.sampling,
            pixels,
            &mut || control.check().map_err(|_| EffectTemporalExecutionError::Canceled),
        )?;
        let image = EffectFloatImage::from_frame(frame, declared.origin)?
            .with_support(self.layout.support().expect("complete temporal raster support"))
            .map_err(unavailable)?;
        self.grid.prepare_input(
            image,
            self.input,
            self.seed,
            &mut |bytes| context.admit(bytes),
            control,
        )
    }
}

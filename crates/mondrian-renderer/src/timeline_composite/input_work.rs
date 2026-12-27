//! Owned inputs to the existing ordered compositor, with borrowed execution authority.

use super::*;
use crate::{TimelineRenderPlanElement as Element, TimelineTransitionInputPlan as Endpoint};
use mondrian_core::{timeline_data::TimelineClipExecutionRef, Resolution};
use mondrian_effects::{
    EffectFrameTileF32, EffectProcessorControl, EffectProcessorInputImage,
    EffectProcessorInputWork, EffectProcessorResources, EffectProcessorSharedInput,
    EffectTemporalExecutionError,
};

mod raw_clip;

/// Producer results in canonical element/endpoint order. These are pre-Clip-FX
/// working images, produced by the original source jobs, title renderer or
/// child-Sequence closure. No decoder or mutable execution owner is captured.
pub enum TimelineCompositeInputSource {
    Pixels {
        placement: TimelineClipExecutionRef,
        frame: CpuColorFrame,
        source_authoring: Resolution,
        source_to_display_affine: [f32; 6],
        processor_input_plan: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
    },
    /// An original producer's admitted full-frame work. This is a present image
    /// whose pixels run only after the source loan returns, on the same bank.
    /// None is used only while consuming that work; it never denotes absence.
    #[non_exhaustive]
    Deferred {
        placement: TimelineClipExecutionRef,
        input: Option<Box<mondrian_effects::PreparedEffectProcessorInput>>,
        color_context: mondrian_timeline::sequence::ProgramColorContext,
        source_authoring: Resolution,
        source_to_display_affine: [f32; 6],
        processor_input_plan: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
        /// Set only by the extracted-batch constructor. Raw pixels or complete
        /// child work cannot stand in for an unexecuted temporal graph.
        prepared_temporal: bool,
    },
    SolidColor {
        placement: TimelineClipExecutionRef,
        processor_input_plan: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
    },
    /// No original image is consumed by this exact frozen graph. The owner
    /// output target supplies the raster, as for source-free temporal Media;
    /// no decoder, title or child-Sequence frame is materialized. Preparation
    /// verifies complete source reachability rather than trusting a NoImage
    /// provider inside an otherwise source-dependent graph.
    Generated {
        placement: TimelineClipExecutionRef,
        processor_input_plan: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
    },
    /// Scope for a pass that borrows the ordered compositor's incoming canvas.
    Adjustment {
        placement: TimelineClipExecutionRef,
        processor_input_plan: Arc<crate::PreparedTimelineClipInputPlan>,
    },
}

impl TimelineCompositeInputSource {
    /// Freeze the canonical sampled child work for each original temporal
    /// demand. Child DSP and coverage cooking run only after the source loan
    /// returns, through the same resource bank and Clip input scope.
    #[allow(clippy::too_many_arguments)]
    pub fn temporal_nested<T>(
        closure: &crate::PreparedVisualFrameClosure<T>,
        node: &crate::PreparedVisualFrameNode<T>,
        batch: &crate::TimelineTemporalDemandBatch,
        scope: Arc<crate::PreparedTimelineClipInputPlan>,
        resolve: &mut impl FnMut(
            crate::PreparedVisualFrameNodeId,
            &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            &mut EffectProcessorControl<'_>,
        ) -> Result<Self, EffectTemporalExecutionError>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        checkpoint(control)?;
        if !batch.is_complete_clip() {
            return Err(unavailable(
                "partial processor input cannot replace complete Clip work",
            ));
        }
        scope.validate_source_demands(batch)?;
        let context = scope
            .source_context()
            .ok_or_else(|| unavailable("temporal child lost its original source context"))?;
        if !Arc::ptr_eq(context.program(), node.program())
            || context.instance_path() != node.instance_path()
            || context.position() != node.position()
            || context.execution_resolution() != node.execution_resolution()
            || context.color_context().media_input(false) != node.color_context().media_input(false)
            || context.color_context().media_input(true) != node.color_context().media_input(true)
        {
            return Err(unavailable(
                "temporal child scope belongs to another original frame node",
            ));
        }
        let mut source_authoring = None;
        let input = batch.clone().prepare_nested_work(
            &scope,
            context.color_context().working_color_space(),
            0,
            &mut |demand, admit, control| {
                let crate::TimelineTemporalSource::NestedSequence {
                    sequence_id,
                    source_sample,
                    ..
                } = demand.source
                else {
                    return Err(unavailable(
                        "temporal child source is not a nested Sequence",
                    ));
                };
                let id = node
                    .nested_child(
                        demand.placement,
                        crate::PreparedVisualNestedSample::Temporal(demand.effect_request),
                    )
                    .ok_or_else(|| unavailable("missing original sampled child binding"))?;
                let child = closure
                    .node(id)
                    .ok_or_else(|| unavailable("missing original sampled child node"))?;
                let projection_valid = match source_sample.boundary() {
                    mondrian_core::SourceSamplingBoundary::Covering => {
                        child.time() <= source_sample.time()
                    }
                    mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                        child.time() < source_sample.time()
                    }
                };
                if child.sequence_id() != sequence_id || !projection_valid {
                    return Err(unavailable(
                        "sampled child differs from its original Sequence or source sample",
                    ));
                }
                if source_authoring
                    .replace(child.author_resolution())
                    .is_some_and(|old| old != child.author_resolution())
                {
                    return Err(unavailable(
                        "sampled child author rasters vary between demands",
                    ));
                }
                let source = resolve(id, admit, control)?;
                source.validate_sampled_child(
                    demand,
                    &scope,
                    child.time(),
                    child.author_resolution(),
                    child.color_context(),
                )?;
                Ok(source)
            },
            admit,
            control,
        )?;
        let mut source = Self::deferred(
            batch.placement(),
            input,
            node.color_context().clone(),
            source_authoring.unwrap_or(node.author_resolution()),
            [1., 0., 0., 0., 1., 0.],
            Some(scope),
            admit,
        )?;
        let Self::Deferred { prepared_temporal, .. } = &mut source else {
            return Err(unavailable("temporal input lost its deferred execution"));
        };
        *prepared_temporal = true;
        Ok(source)
    }

    pub(crate) fn validate_sampled_child(
        &self,
        demand: &crate::TimelineTemporalSourceDemand,
        scope: &Arc<crate::PreparedTimelineClipInputPlan>,
        time: mondrian_core::TimelineTime,
        author_resolution: Resolution,
        color: &mondrian_timeline::sequence::ProgramColorContext,
    ) -> Result<(), EffectTemporalExecutionError> {
        let Self::Deferred {
            placement,
            input: Some(input),
            processor_input_plan: Some(plan),
            color_context,
            source_authoring,
            prepared_temporal: false,
            ..
        } = self
        else {
            return Err(unavailable(
                "sampled child has no admitted complete input work",
            ));
        };
        let image = deferred_image(input)?;
        if *placement != demand.placement
            || !Arc::ptr_eq(plan, scope)
            || image.time != time
            || image.extent != demand.effect_request.frame_extent()
            || image.sampling != demand.effect_request.sampling()
            || *source_authoring != author_resolution
            || color_context.media_input(false) != color.media_input(false)
            || color_context.media_input(true) != color.media_input(true)
        {
            return Err(unavailable(
                "sampled child image differs from its original temporal demand",
            ));
        }
        Ok(())
    }

    /// Freeze an extracted Clip batch without executing it in the producer
    /// loan. The original input scope and resource bank remain authoritative.
    #[allow(clippy::too_many_arguments)]
    pub fn temporal(
        batch: &crate::TimelineTemporalDemandBatch,
        frames: mondrian_effects::PreparedTemporalFrameSet,
        scope: Arc<crate::PreparedTimelineClipInputPlan>,
        color_context: mondrian_timeline::sequence::ProgramColorContext,
        source_authoring: Resolution,
        source_to_display_affine: [f32; 6],
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        if !batch.is_complete_clip() {
            return Err(unavailable(
                "a processor's upstream value cannot replace a complete Clip graph",
            ));
        }
        scope.validate_source_demands(batch)?;
        let scope = if let Some(domain) = batch.title_image_domain() {
            Arc::new(
                scope
                    .as_ref()
                    .clone()
                    .with_title_image_domain(domain)
                    .map_err(|error| unavailable(error.to_string()))?,
            )
        } else {
            scope
        };
        let work = PreparedTimelineTemporalInput {
            batch: batch.clone(),
            sources: PreparedTimelineTemporalSources::Ready(frames),
            scope: scope.clone(),
            origin: [0, 0],
            scope_backing_bytes: 0,
        };
        let input = mondrian_effects::PreparedEffectProcessorInput::from_work(work, admit)?;
        let mut source = Self::deferred(
            batch.placement(),
            input,
            color_context,
            source_authoring,
            source_to_display_affine,
            Some(scope),
            admit,
        )?;
        let Self::Deferred { prepared_temporal, .. } = &mut source else {
            return Err(unavailable("temporal input lost its deferred execution"));
        };
        *prepared_temporal = true;
        Ok(source)
    }

    /// Admit the deferred preparation before boxing its large inline temporal
    /// alternative. Eager source arrays keep their existing compact layout.
    pub fn deferred(
        placement: TimelineClipExecutionRef,
        input: mondrian_effects::PreparedEffectProcessorInput,
        color_context: mondrian_timeline::sequence::ProgramColorContext,
        source_authoring: Resolution,
        source_to_display_affine: [f32; 6],
        processor_input_plan: Option<Arc<crate::PreparedTimelineClipInputPlan>>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        deferred_image(&input)?;
        admit(sum([
            input.retained_source_bytes(),
            std::mem::size_of::<mondrian_effects::PreparedEffectProcessorInput>(),
        ])?)?;
        Ok(Self::Deferred {
            placement,
            input: Some(Box::new(input)),
            color_context,
            source_authoring,
            source_to_display_affine,
            processor_input_plan,
            prepared_temporal: false,
        })
    }

    pub(super) fn completes_temporal_batch(&self) -> bool {
        matches!(self, Self::Deferred { prepared_temporal: true, .. })
    }

    pub(super) fn completed_temporal_placement(&self) -> Option<TimelineClipExecutionRef> {
        match self {
            Self::Deferred { placement, prepared_temporal: true, .. } => Some(*placement),
            _ => None,
        }
    }

    fn processor_input_plan(&self) -> Option<&Arc<crate::PreparedTimelineClipInputPlan>> {
        match self {
            Self::Pixels { processor_input_plan, .. }
            | Self::Deferred { processor_input_plan, .. }
            | Self::SolidColor { processor_input_plan, .. }
            | Self::Generated { processor_input_plan, .. } => processor_input_plan.as_ref(),
            Self::Adjustment { processor_input_plan, .. } => Some(processor_input_plan),
        }
    }

    pub(super) fn producer_backing_bytes(&self) -> Result<usize, EffectTemporalExecutionError> {
        match self {
            Self::Pixels { frame, .. } => backing::<[f32; 4]>(frame.rgba_f32().data.capacity()),
            Self::Deferred { input, .. } => sum([
                input
                    .as_ref()
                    .ok_or_else(|| unavailable("deferred source was already consumed"))?
                    .retained_source_bytes(),
                std::mem::size_of::<mondrian_effects::PreparedEffectProcessorInput>(),
            ]),
            Self::SolidColor { .. } | Self::Generated { .. } | Self::Adjustment { .. } => Ok(0),
        }
    }
}

// A selected image may be backed by pixels or by a source-free graph. Both
// paths lower to the same existing compositor, for ordinary and endpoint layers.
enum InputImageLayer<'a> {
    Media(TimelineMediaLayer<'a>),
    Generated(TimelineSolidColorLayer),
    Deferred,
}

impl<'a> InputImageLayer<'a> {
    fn into_element(self) -> Option<TimelineCompositeElement<'a>> {
        match self {
            Self::Media(layer) => Some(TimelineCompositeElement::Media(layer)),
            Self::Generated(layer) => Some(TimelineCompositeElement::SolidColor(layer)),
            Self::Deferred => None,
        }
    }
    fn into_endpoint(self) -> Option<TimelineTransitionInput<'a>> {
        match self {
            Self::Media(layer) => Some(TimelineTransitionInput::Media(layer)),
            Self::Generated(layer) => Some(TimelineTransitionInput::SolidColor(layer)),
            Self::Deferred => None,
        }
    }
}

/// A complete immutable ordered input. It retains the canonical Timeline plan
/// and frozen producer values; execution borrows the waiting invocation's bank,
/// Control, source service and original owner's read-only CPU lease.
pub struct PreparedTimelineCompositeInput {
    image: EffectProcessorInputImage,
    frame_seed: i64,
    elements: Vec<Element>,
    sources: Vec<TimelineCompositeInputSource>,
    output_authoring: Resolution,
    working_space: WorkingColorSpace,
    cpu: TimelineCpuVisualExecutionLease,
    retained_bytes: usize,
    // Borrowed from the still-active enclosing named invocation. That owner
    // admits this scope's allocation and pixels for the entire native call.
    transition_backdrop: Option<std::sync::Weak<TimelineTransitionInputScope>>,
    pub(super) adjustment_scope: Option<std::sync::Weak<crate::PreparedTimelineClipInputPlan>>,
    // A historical common prefix is prepared without running DSP. Its result
    // belongs to the original resource bank for the named call's lifetime.
    shared_backdrop: bool,
    source_context: Option<Arc<crate::PreparedVisualFrameSourceContext>>,
}

/// One original extracted Clip graph plus its frozen source coverage. This
/// only binds the Clip scope; execution delegates to the existing temporal
/// executor on the waiting invocation's bank after its producer loan returns.
struct PreparedTimelineTemporalInput {
    batch: crate::TimelineTemporalDemandBatch,
    sources: PreparedTimelineTemporalSources,
    scope: Arc<crate::PreparedTimelineClipInputPlan>,
    origin: [i32; 2],
    scope_backing_bytes: usize,
}

impl crate::TimelineTemporalDemandBatch {
    pub(crate) fn prepare_nested_work(
        self,
        scope: &Arc<crate::PreparedTimelineClipInputPlan>,
        working_space: WorkingColorSpace,
        scope_backing_bytes: usize,
        resolve: &mut impl FnMut(
            &crate::TimelineTemporalSourceDemand,
            &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
            &mut EffectProcessorControl<'_>,
        )
            -> Result<TimelineCompositeInputSource, EffectTemporalExecutionError>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let count = self.source_demands().len();
        admit(backing::<TimelineCompositeInputSource>(count)?)?;
        let mut sources = Vec::with_capacity(count);
        let mut retained_bytes = backing::<TimelineCompositeInputSource>(sources.capacity())?;
        for demand in self.source_demands() {
            checkpoint(control)?;
            let source = resolve(
                demand,
                &mut |bytes| admit(sum([retained_bytes, bytes])?),
                control,
            )?;
            retained_bytes = sum([retained_bytes, source.producer_backing_bytes()?])?;
            admit(retained_bytes)?;
            sources.push(source);
        }
        mondrian_effects::PreparedEffectProcessorInput::from_work(
            PreparedTimelineTemporalInput {
                batch: self,
                sources: PreparedTimelineTemporalSources::Nested {
                    sources,
                    retained_bytes,
                    working_space,
                },
                scope: scope.clone(),
                origin: [0, 0],
                scope_backing_bytes,
            },
            admit,
        )
    }

    pub(crate) fn prepare_scoped_processor_input(
        self,
        frames: mondrian_effects::PreparedTemporalFrameSet,
        scope: crate::PreparedTimelineClipInputPlan,
        origin: [i32; 2],
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        if self.is_complete_clip() {
            return Err(unavailable(
                "complete Clip work is not a processor input prefix",
            ));
        }
        scope.validate_source_demands(&self)?;
        let scope_backing_bytes = sum([
            std::mem::size_of::<crate::PreparedTimelineClipInputPlan>(),
            2 * std::mem::size_of::<usize>(),
        ])?;
        admit(sum([
            frames.retained_coverage_bytes(),
            scope_backing_bytes,
            std::mem::size_of::<PreparedTimelineTemporalInput>(),
        ])?)?;
        self.prepare_scoped_work(frames, Arc::new(scope), origin, admit)
    }

    /// Attach validated coverage and its admitted scope to the original
    /// temporal executor, for either complete Clip or upstream work.
    pub(crate) fn prepare_scoped_work(
        self,
        frames: mondrian_effects::PreparedTemporalFrameSet,
        scope: Arc<crate::PreparedTimelineClipInputPlan>,
        origin: [i32; 2],
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let scope_backing_bytes = sum([
            std::mem::size_of::<crate::PreparedTimelineClipInputPlan>(),
            2 * std::mem::size_of::<usize>(),
        ])?;
        mondrian_effects::PreparedEffectProcessorInput::from_work(
            PreparedTimelineTemporalInput {
                batch: self,
                sources: PreparedTimelineTemporalSources::Ready(frames),
                scope,
                origin,
                scope_backing_bytes,
            },
            admit,
        )
    }
}

enum PreparedTimelineTemporalSources {
    Ready(mondrian_effects::PreparedTemporalFrameSet),
    Nested {
        sources: Vec<TimelineCompositeInputSource>,
        retained_bytes: usize,
        working_space: WorkingColorSpace,
    },
}

impl EffectProcessorInputWork for PreparedTimelineTemporalInput {
    fn image(&self) -> EffectProcessorInputImage {
        let request = self.batch.execution_request();
        EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: request.output_time(),
            extent: request.frame_extent(),
            sampling: request.sampling(),
            roi: request.output_roi(),
            origin: self.origin,
            format: scene_linear_float_format(ColorFrameAlpha::StraightCoverage),
        }
    }

    fn retained_source_bytes(&self) -> usize {
        self.scope_backing_bytes
            + match &self.sources {
                PreparedTimelineTemporalSources::Ready(frames) => frames.retained_coverage_bytes(),
                PreparedTimelineTemporalSources::Nested { retained_bytes, .. } => *retained_bytes,
            }
    }

    fn execute(
        self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        let (mut frames, held) = match self.sources {
            PreparedTimelineTemporalSources::Ready(frames) => {
                let held = held_bytes
                    .checked_sub(frames.retained_coverage_bytes())
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                (frames, held)
            }
            PreparedTimelineTemporalSources::Nested {
                mut sources,
                mut retained_bytes,
                working_space,
            } => {
                let held = materialize_deferred_sources(
                    &mut sources,
                    working_space,
                    &mut retained_bytes,
                    resources,
                    held_bytes,
                    control,
                )?;
                let mut next = 0;
                let frames = self.scope.prepare_sources(
                    &self.batch,
                    working_space,
                    &mut |_, _| {
                        let Some(TimelineCompositeInputSource::Pixels { frame, .. }) =
                            sources.get(next)
                        else {
                            return Err(unavailable(
                                "temporal child source has no materialized pixels",
                            ));
                        };
                        next += 1;
                        Ok(frame.clone())
                    },
                    &mut |bytes| admit_transient(resources, sum([held, bytes])?),
                    control,
                )?;
                if next != sources.len() {
                    return Err(unavailable(
                        "temporal child retained unused source bindings",
                    ));
                }
                (
                    frames,
                    held.checked_sub(retained_bytes)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )
            }
        };
        control.with_input_scope(self.scope.clone(), |control| {
            self.batch
                .execute_processor_input(resources, &mut frames, held, control)
                .map(|output| output.into_tile())
        })
    }
}

fn unavailable(reason: impl Into<String>) -> EffectTemporalExecutionError {
    EffectExecutionError::InputUnavailable { reason: reason.into() }.into()
}

fn deferred_image(
    input: &mondrian_effects::PreparedEffectProcessorInput,
) -> Result<EffectProcessorInputImage, EffectTemporalExecutionError> {
    let image = input
        .image()
        .ok_or_else(|| unavailable("deferred pixel source has no present image"))?;
    if image.origin != [0, 0]
        || image.roi != image.extent.full_frame_roi()
        || image.format.precision() != EffectWorkingPrecision::Float32
        || image.format.domain() != EffectColorDomain::SceneLinearRgb
    {
        return Err(unavailable(
            "deferred source must produce a complete Float32 working image",
        ));
    }
    Ok(image)
}

fn sum(parts: impl IntoIterator<Item = usize>) -> Result<usize, EffectTemporalExecutionError> {
    parts.into_iter().try_fold(0usize, |total, bytes| {
        total
            .checked_add(bytes)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)
    })
}

fn backing<T>(capacity: usize) -> Result<usize, EffectTemporalExecutionError> {
    capacity
        .checked_mul(std::mem::size_of::<T>())
        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)
}

fn admit_transient(
    resources: &mut EffectProcessorResources<'_>,
    bytes: usize,
) -> Result<(), EffectTemporalExecutionError> {
    resources.acquire_transient(bytes).map_err(|error| {
        EffectTemporalExecutionError::WorkingSetBudgetExceeded {
            required_bytes: error.required_bytes,
            budget_bytes: error.available_bytes,
        }
    })
}

impl PreparedTimelineCompositeInput {
    /// Sources and plan containers must have been admitted by their original
    /// producer before materialization. This verifies exact bindings and accounts
    /// for their retained backing; `PreparedEffectProcessorInput::from_work`
    /// admits that complete backing plus the work allocation before boxing.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        image: EffectProcessorInputImage,
        frame_seed: i64,
        elements: Vec<Element>,
        sources: Vec<TimelineCompositeInputSource>,
        output_authoring: Resolution,
        working_space: WorkingColorSpace,
        cpu: TimelineCpuVisualExecutionLease,
    ) -> Result<Self, EffectTemporalExecutionError> {
        if image.origin != [0, 0]
            || image.extent.width() == 0
            || image.extent.height() == 0
            || image.format.precision() != EffectWorkingPrecision::Float32
            || image.format.domain() != EffectColorDomain::SceneLinearRgb
            || u64::from(image.roi.x()) + u64::from(image.roi.width())
                > u64::from(image.extent.width())
            || u64::from(image.roi.y()) + u64::from(image.roi.height())
                > u64::from(image.extent.height())
        {
            return Err(unavailable(
                "complete Timeline input has invalid canvas, ROI or working format",
            ));
        }
        let mut work = Self {
            image,
            frame_seed,
            elements,
            sources,
            output_authoring,
            working_space,
            cpu,
            retained_bytes: 0,
            transition_backdrop: None,
            adjustment_scope: None,
            shared_backdrop: false,
            source_context: None,
        };
        // Validate without allocating a second layer list or touching DSP.
        let mut next = 0;
        for element in &work.elements {
            work.lower(element, &mut next)?;
        }
        if next != work.sources.len() {
            return Err(unavailable(
                "complete Timeline input has unused source bindings",
            ));
        }
        let mut retained = sum([
            backing::<Element>(work.elements.capacity())?,
            backing::<TimelineCompositeInputSource>(work.sources.capacity())?,
        ])?;
        for element in &work.elements {
            let extra = match element {
                Element::RegisteredTransition(p) => p.retained_bytes_estimate(),
                Element::BasicTitle(p) => {
                    sum([p.title.text.capacity(), p.title.font_family.capacity()])?
                }
                Element::CrossDissolve(p) => sum([
                    std::mem::size_of::<crate::TimelineCrossDissolvePlan>(),
                    endpoint_backing(&p.left)?,
                    endpoint_backing(&p.right)?,
                ])?,
                _ => 0,
            };
            retained = sum([retained, extra])?;
        }
        for (index, source) in work.sources.iter().enumerate() {
            if let Some(plan) = source.processor_input_plan()
                && !work.sources[..index].iter().any(|old| {
                    old.processor_input_plan().is_some_and(|other| Arc::ptr_eq(plan, other))
                })
            {
                // Retain each scope allocation once, including Arc ownership.
                // Its original program is already owned by the admitting job.
                retained = sum([
                    retained,
                    std::mem::size_of::<crate::PreparedTimelineClipInputPlan>(),
                    2 * std::mem::size_of::<usize>(),
                ])?;
            }
            if let TimelineCompositeInputSource::Pixels { frame, .. } = source {
                // Arc aliases retain the same pixel allocation once. No map,
                // source copy or new cache is needed for this preparation pass.
                let seen = work.sources[..index].iter().any(|old| {
                    matches!(old,
                    TimelineCompositeInputSource::Pixels { frame: other, .. }
                        if frame.shares_storage_with(other))
                });
                if !seen {
                    retained = sum([
                        retained,
                        backing::<[f32; 4]>(frame.rgba_f32().data.capacity())?,
                    ])?;
                }
            }
            if let TimelineCompositeInputSource::Deferred { input, .. } = source {
                retained = sum([
                    retained,
                    input
                        .as_ref()
                        .ok_or_else(|| unavailable("deferred source was already consumed"))?
                        .retained_source_bytes(),
                    std::mem::size_of::<mondrian_effects::PreparedEffectProcessorInput>(),
                ])?;
            }
        }
        work.retained_bytes = retained;
        Ok(work)
    }

    pub(super) fn with_source_context(
        mut self,
        context: Arc<crate::PreparedVisualFrameSourceContext>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        self.retained_bytes = sum([
            self.retained_bytes,
            std::mem::size_of::<crate::PreparedVisualFrameSourceContext>(),
            2 * std::mem::size_of::<usize>(),
        ])?;
        self.source_context = Some(context);
        Ok(self)
    }

    /// Bind one canonical endpoint to its enclosing Transition's shared stack.
    /// The source service must pass the original compiler binding and slot;
    /// complete lower-stack plans are rejected to prevent double compositing.
    /// No pixels or DSP are produced here. Execution rechecks that the admitting
    /// parent scope is still active; this work cannot escape into another call.
    pub fn with_transition_backdrop(
        mut self,
        binding: &mondrian_effects::EffectProcessorNamedInputBinding,
        slot: u16,
        scope: Arc<TimelineTransitionInputScope>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        use mondrian_core::timeline_data::TimelineClipEndpointContext;
        if self.transition_backdrop.is_some() {
            return Err(unavailable(
                "Transition endpoint already has an invocation binding",
            ));
        }
        let backdrop = scope.backdrop(binding, scope.sequence_time())?;
        if self.working_space != scope.working_color_space() {
            return Err(unavailable(
                "Transition endpoint working color space differs from its shared backdrop",
            ));
        }
        if slot >= 2
            || self.image.extent != backdrop.extent()
            || self.image.sampling != backdrop.sampling()
            || self.elements.len() > 1
        {
            return Err(unavailable(
                "Transition endpoint differs from its admitted input canvas or slot",
            ));
        }
        let mondrian_effects::EffectProcessorOccurrenceId::VideoTransition(id) =
            binding.occurrence_id()
        else {
            return Err(unavailable(
                "Transition endpoint requires its real author occurrence",
            ));
        };
        if let Some(element) = self.elements.first() {
            let placement = match element {
                Element::Media(p) => p.placement,
                Element::SolidColor(p) => p.placement,
                Element::BasicTitle(p) => p.placement,
                Element::NestedSequence(p) => p.placement,
                _ => {
                    return Err(unavailable(
                        "Transition input must contain only its canonical endpoint",
                    ))
                }
            };
            let expected = if slot == 0 {
                TimelineClipEndpointContext::TransitionLeft { transition_id: id }
            } else {
                TimelineClipEndpointContext::TransitionRight { transition_id: id }
            };
            if placement.endpoint != expected {
                return Err(unavailable(
                    "Transition input belongs to another endpoint or author occurrence",
                ));
            }
        }
        // A queued/abandoned work item must not retain the parent's pixels.
        // Conservatively charge its weak Arc allocation, not the borrowed image.
        self.retained_bytes = sum([
            self.retained_bytes,
            TimelineTransitionInputScope::allocation_bytes(),
        ])?;
        self.shared_backdrop = self.image.time != scope.sequence_time();
        self.transition_backdrop = Some(Arc::downgrade(&scope));
        Ok(self)
    }

    fn sampled(&self) -> Resolution {
        Resolution {
            width: self.image.extent.width(),
            height: self.image.extent.height(),
        }
    }

    fn source(
        &self,
        placement: TimelineClipExecutionRef,
        next: &mut usize,
        graph: &CompiledEffectGraph,
    ) -> Result<&TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let source = self
            .sources
            .get(*next)
            .ok_or_else(|| unavailable("complete Timeline input is missing a source binding"))?;
        let actual = match source {
            TimelineCompositeInputSource::Pixels { placement, .. }
            | TimelineCompositeInputSource::Deferred { placement, .. }
            | TimelineCompositeInputSource::SolidColor { placement, .. }
            | TimelineCompositeInputSource::Generated { placement, .. }
            | TimelineCompositeInputSource::Adjustment { placement, .. } => *placement,
        };
        let scope = source.processor_input_plan();
        if actual != placement {
            return Err(unavailable(
                "complete Timeline source order or placement differs from the canonical plan",
            ));
        }
        if matches!(source, TimelineCompositeInputSource::Generated { .. })
            && if let Some(scope) = scope {
                scope
                    .program()
                    .clip_requires_source_image(placement, graph)
                    .map_err(|error| unavailable(error.to_string()))?
            } else {
                graph.requires_source_image()
            }
        {
            return Err(unavailable(
                "generated Timeline input graph still consumes its original image",
            ));
        }
        if let Some(scope) = scope {
            // Image sample time and owning attempt time differ for history.
            // Occurrence and endpoint must still be the same canonical Clip.
            let mut owner = scope.placement();
            owner.clip_time = placement.clip_time;
            if owner != placement {
                return Err(unavailable(
                    "complete Timeline source scope belongs to another Clip or endpoint",
                ));
            }
        } else if graph.requires_processor_input_service() {
            return Err(unavailable(
                "complete Timeline native Clip input is missing its original source scope",
            ));
        }
        *next += 1;
        Ok(source)
    }

    #[allow(clippy::too_many_arguments)]
    fn media(
        &self,
        placement: TimelineClipExecutionRef,
        graph: &Arc<CompiledEffectGraph>,
        opacity: f32,
        blend_mode: BlendMode,
        transform: [f32; 6],
        frame_seed: i64,
        next: &mut usize,
    ) -> Result<InputImageLayer<'_>, EffectTemporalExecutionError> {
        let source = self.source(placement, next, graph)?;
        if let TimelineCompositeInputSource::Deferred {
            input,
            source_authoring,
            source_to_display_affine,
            ..
        } = source
        {
            let image = deferred_image(
                input
                    .as_ref()
                    .ok_or_else(|| unavailable("deferred source was already consumed"))?,
            )?;
            let interpreted =
                mondrian_core::compose_picture_affine(transform, *source_to_display_affine)
                    .ok_or_else(|| {
                        unavailable("deferred source interpretation geometry is invalid")
                    })?;
            crate::project_affine_to_sampled_extents(
                interpreted,
                *source_authoring,
                Resolution {
                    width: image.extent.width(),
                    height: image.extent.height(),
                },
                self.output_authoring,
                self.sampled(),
            )
            .ok_or_else(|| unavailable("deferred source projection geometry is invalid"))?;
            return Ok(InputImageLayer::Deferred);
        }
        if let TimelineCompositeInputSource::Generated { processor_input_plan, .. } = source {
            let transform = crate::project_affine_to_sampled_extents(
                transform,
                self.output_authoring,
                self.sampled(),
                self.output_authoring,
                self.sampled(),
            )
            .ok_or_else(|| unavailable("generated Timeline transform geometry is invalid"))?;
            return Ok(InputImageLayer::Generated(TimelineSolidColorLayer {
                // Clear staging only: the complete graph was proved unable
                // to observe its entering image. This is not missing-media data.
                color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
                opacity,
                blend_mode,
                transform,
                effect_graph: graph.clone(),
                frame_seed,
                processor_input_plan: processor_input_plan.clone(),
            }));
        }
        let TimelineCompositeInputSource::Pixels {
            frame,
            source_authoring,
            source_to_display_affine,
            processor_input_plan,
            ..
        } = source
        else {
            return Err(unavailable(
                "pixel producer was bound to a procedural source",
            ));
        };
        let interpreted =
            mondrian_core::compose_picture_affine(transform, *source_to_display_affine)
                .ok_or_else(|| {
                    unavailable("complete Timeline source interpretation geometry is invalid")
                })?;
        let pixels = frame.rgba_f32();
        let transform = crate::project_affine_to_sampled_extents(
            interpreted,
            *source_authoring,
            Resolution { width: pixels.width, height: pixels.height },
            self.output_authoring,
            self.sampled(),
        )
        .ok_or_else(|| unavailable("complete Timeline pixel transform geometry is invalid"))?;
        Ok(InputImageLayer::Media(TimelineMediaLayer {
            frame,
            opacity,
            blend_mode,
            transform,
            effect_graph: graph.clone(),
            frame_seed,
            processor_input_plan: processor_input_plan.clone(),
        }))
    }

    fn solid(
        &self,
        p: &crate::TimelineSolidColorPlan,
        next: &mut usize,
    ) -> Result<TimelineSolidColorLayer, EffectTemporalExecutionError> {
        let (TimelineCompositeInputSource::SolidColor { processor_input_plan, .. }
        | TimelineCompositeInputSource::Generated { processor_input_plan, .. }) =
            self.source(p.placement, next, &p.effect_graph)?
        else {
            return Err(unavailable(
                "procedural producer was bound to a pixel source",
            ));
        };
        let transform = crate::project_affine_to_sampled_extents(
            p.transform,
            self.output_authoring,
            self.sampled(),
            self.output_authoring,
            self.sampled(),
        )
        .ok_or_else(|| unavailable("complete Timeline procedural transform geometry is invalid"))?;
        Ok(TimelineSolidColorLayer {
            color: p.color,
            opacity: p.opacity,
            blend_mode: p.blend_mode,
            transform,
            effect_graph: p.effect_graph.clone(),
            frame_seed: p.frame_seed,
            processor_input_plan: processor_input_plan.clone(),
        })
    }

    fn endpoint(
        &self,
        p: &Endpoint,
        next: &mut usize,
    ) -> Result<Option<TimelineTransitionInput<'_>>, EffectTemporalExecutionError> {
        Ok(match p {
            Endpoint::Transparent => Some(TimelineTransitionInput::Transparent),
            Endpoint::SolidColor(p) => {
                Some(TimelineTransitionInput::SolidColor(self.solid(p, next)?))
            }
            Endpoint::Media(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_endpoint(),
            Endpoint::BasicTitle(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_endpoint(),
            Endpoint::NestedSequence(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_endpoint(),
        })
    }

    fn lower<'a>(
        &'a self,
        p: &'a Element,
        next: &mut usize,
    ) -> Result<Option<TimelineCompositeElement<'a>>, EffectTemporalExecutionError> {
        Ok(match p {
            Element::Media(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_element(),
            Element::BasicTitle(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_element(),
            Element::NestedSequence(p) => self
                .media(
                    p.placement,
                    &p.effect_graph,
                    p.opacity,
                    p.blend_mode,
                    p.transform,
                    p.frame_seed,
                    next,
                )?
                .into_element(),
            Element::SolidColor(p) => {
                Some(TimelineCompositeElement::SolidColor(self.solid(p, next)?))
            }
            Element::Adjustment(p) => {
                let processor_input_plan = if p.effect_graph.requires_processor_input_service() {
                    let TimelineCompositeInputSource::Adjustment { processor_input_plan, .. } =
                        self.source(p.placement, next, &p.effect_graph)?
                    else {
                        return Err(unavailable(
                            "Adjustment input requires its original pass scope",
                        ));
                    };
                    Some(processor_input_plan.clone())
                } else {
                    None
                };
                Some(TimelineCompositeElement::Adjustment(
                    TimelineAdjustmentLayer {
                        effect_graph: p.effect_graph.clone(),
                        opacity: p.opacity,
                        blend_policy: p.blend_policy,
                        frame_seed: p.frame_seed,
                        processor_input_plan,
                    },
                ))
            }
            Element::TimelineGrade(p) => Some(TimelineCompositeElement::Adjustment(
                TimelineAdjustmentLayer {
                    processor_input_plan: None,
                    effect_graph: p.effect_graph.clone(),
                    opacity: 1.0,
                    blend_policy: mondrian_core::EffectPassBlendPolicy::Mix,
                    frame_seed: p.frame_seed,
                },
            )),
            Element::RegisteredTransition(p) => {
                let mut layer = p.composite_layer(p.output_alpha());
                layer.source_context = self.source_context.clone();
                Some(TimelineCompositeElement::RegisteredTransition(layer))
            }
            Element::CrossDissolve(p) => {
                if !p.progress.is_finite() || !(0.0..=1.0).contains(&p.progress) {
                    return Err(unavailable(
                        "complete Timeline Cross Dissolve progress is invalid",
                    ));
                }
                // Validate both endpoints even while one is still deferred.
                let left = self.endpoint(&p.left, next)?;
                let right = self.endpoint(&p.right, next)?;
                let (Some(left), Some(right)) = (left, right) else {
                    return Ok(None);
                };
                Some(TimelineCompositeElement::CrossDissolve(
                    TimelineCrossDissolveLayer { left, right, progress: p.progress as f32 },
                ))
            }
        })
    }
}

fn endpoint_backing(p: &Endpoint) -> Result<usize, EffectTemporalExecutionError> {
    match p {
        Endpoint::BasicTitle(p) => sum([p.title.text.capacity(), p.title.font_family.capacity()]),
        _ => Ok(0),
    }
}

impl EffectProcessorInputWork for PreparedTimelineCompositeInput {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }
    fn retained_source_bytes(&self) -> usize {
        self.retained_bytes
    }

    fn execute(
        mut self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        checkpoint(control)?;
        let mut options = TimelineCompositeOptions::default();
        if let Some(scope) = &self.adjustment_scope {
            let scope = scope
                .upgrade()
                .filter(|scope| control.input_scope_raster(scope).is_some())
                .ok_or_else(|| unavailable("historical backdrop outlived its Adjustment pass"))?;
            options.background = scope.composite_background();
        }
        let backdrop_scope = self
            .transition_backdrop
            .as_ref()
            .map(|scope| {
                scope.upgrade().ok_or_else(|| {
                    unavailable("Transition endpoint outlived its admitting invocation")
                })
            })
            .transpose()?;
        if let Some(scope) = &backdrop_scope
            && (!control
                .input_scope::<TimelineTransitionInputScope>()
                .is_some_and(|active| Arc::ptr_eq(&active, scope))
                || !control.resolves_named_processor_inputs())
        {
            return Err(unavailable(
                "Transition endpoint outlived its admitting invocation",
            ));
        }
        if self.image.roi.is_empty() {
            return self.execute_pixels(None, options, resources, held_bytes, control);
        }
        if self.shared_backdrop {
            let scope = backdrop_scope.ok_or_else(|| {
                unavailable("historical input lost its original Transition scope")
            })?;
            let current = scope.backdrop(scope.binding(), scope.sequence_time())?;
            let image = EffectProcessorInputImage {
                support: mondrian_effects::EffectProcessorInputSupport::Raster,
                time: self.image.time,
                extent: current.extent(),
                // The historical prefix uses the complete-input producer's
                // contract. Current pixels cannot define another time's format.
                format: self.image.format,
                sampling: current.sampling(),
                roi: current.extent().full_frame_roi(),
                origin: [0, 0],
            };
            return resources.with_shared_input_f32(
                &scope,
                EffectProcessorSharedInput::Common,
                image,
                held_bytes,
                control,
                |backdrop, resources, control| {
                    self.execute_pixels(Some(backdrop), options, resources, held_bytes, control)
                },
            );
        }
        let backdrop = backdrop_scope
            .as_ref()
            .map(|scope| scope.backdrop(scope.binding(), self.image.time))
            .transpose()?;
        self.execute_pixels(backdrop, options, resources, held_bytes, control)
    }
}

fn materialize_deferred_sources(
    sources: &mut [TimelineCompositeInputSource],
    working_space: WorkingColorSpace,
    retained_bytes: &mut usize,
    resources: &mut EffectProcessorResources<'_>,
    mut held: usize,
    control: &mut EffectProcessorControl<'_>,
) -> Result<usize, EffectTemporalExecutionError> {
    let frame_owner = std::mem::size_of::<WorkingRgbaF32Frame>() + 2 * std::mem::size_of::<usize>();
    for source in sources {
        let TimelineCompositeInputSource::Deferred {
            placement,
            input,
            color_context,
            source_authoring,
            source_to_display_affine,
            processor_input_plan,
            prepared_temporal: _,
        } = source
        else {
            continue;
        };
        checkpoint(control)?;
        let prepared = input
            .take()
            .ok_or_else(|| unavailable("deferred source was already consumed"))?;
        let image = deferred_image(&prepared)?;
        let prepared_backing = prepared.retained_source_bytes();
        let released = sum([
            prepared_backing,
            std::mem::size_of::<mondrian_effects::PreparedEffectProcessorInput>(),
        ])?;
        let without = held
            .checked_sub(released)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        // Keep the preparation box in the live envelope until execution
        // returns; the admitted work adds its own backing exactly once.
        let output = (*prepared).execute(
            resources,
            held.checked_sub(prepared_backing)
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            control,
        )?;
        if output.time() != image.time
            || output.frame_extent() != image.extent
            || output.sampling() != image.sampling
            || output.format() != image.format
            || output.roi() != image.roi
        {
            return Err(unavailable(
                "deferred output differs from its frozen image contract",
            ));
        }
        let pixels_bytes = output.retained_bytes();
        admit_transient(resources, sum([without, pixels_bytes, frame_owner])?)?;
        let pixels = match Arc::try_unwrap(output.into_shared_pixels()) {
            Ok(pixels) => pixels,
            Err(shared) => {
                let copy_bytes = backing::<[f32; 4]>(shared.len())?;
                admit_transient(
                    resources,
                    sum([without, pixels_bytes, copy_bytes, frame_owner])?,
                )?;
                shared.as_ref().clone()
            }
        };
        let mut frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            width: image.extent.width(),
            height: image.extent.height(),
            sampling: image.sampling,
            alpha: image.format.alpha(),
            color_space: color_context.working_color_space(),
            data: pixels,
        });
        if color_context.working_color_space() != working_space {
            // WorkingColorModule makes one output Vec and preserves the
            // established association/coverage boundary. Admit that exact
            // overlap before calling the existing color implementation.
            admit_transient(
                resources,
                sum([
                    without,
                    backing::<[f32; 4]>(frame.rgba_f32().data.capacity())?,
                    backing::<[f32; 4]>(frame.rgba_f32().data.len())?,
                    frame_owner,
                    frame_owner,
                ])?,
            )?;
            frame = crate::color::WorkingColorModule::execute_cpu(
                &frame,
                working_space,
                color_context.engine().clone(),
                &mut crate::RenderCpuColorExecutionSession::new(0),
            )
            .map_err(|error| unavailable(error.to_string()))?
            .into_frame();
        }
        checkpoint(control)?;
        let retained = sum([
            backing::<[f32; 4]>(frame.rgba_f32().data.capacity())?,
            frame_owner,
        ])?;
        held = sum([without, retained])?;
        *retained_bytes = retained_bytes
            .checked_sub(released)
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        *retained_bytes = sum([*retained_bytes, retained])?;
        *source = TimelineCompositeInputSource::Pixels {
            placement: *placement,
            frame,
            source_authoring: *source_authoring,
            source_to_display_affine: *source_to_display_affine,
            processor_input_plan: processor_input_plan.take(),
        };
    }
    Ok(held)
}

impl PreparedTimelineCompositeInput {
    fn execute_pixels(
        &mut self,
        backdrop: Option<mondrian_effects::EffectFloatFrameView<'_>>,
        options: TimelineCompositeOptions,
        resources: &mut EffectProcessorResources<'_>,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        let held_bytes = if self.image.roi.is_empty() {
            held_bytes
        } else {
            materialize_deferred_sources(
                &mut self.sources,
                self.working_space,
                &mut self.retained_bytes,
                resources,
                held_bytes,
                control,
            )?
        };
        let admit = |resources: &mut EffectProcessorResources<'_>, extra| {
            resources.acquire_transient(sum([held_bytes, extra])?).map_err(|error| {
                EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: error.required_bytes,
                    budget_bytes: error.available_bytes,
                }
            })
        };
        let pixels = if self.image.roi.is_empty() {
            Vec::new()
        } else {
            let requested = backing::<TimelineCompositeElement<'_>>(self.elements.len())?;
            admit(resources, requested)?;
            let mut elements = Vec::with_capacity(self.elements.len());
            let layer_bytes = backing::<TimelineCompositeElement<'_>>(elements.capacity())?;
            admit(resources, layer_bytes)?;
            let mut next = 0;
            for p in &self.elements {
                elements.push(self.lower(p, &mut next)?.ok_or_else(|| {
                    unavailable("deferred source was not materialized before composition")
                })?);
            }
            let frame = if let Some(backdrop) = backdrop {
                composite_timeline_input_f32_over_with_resources(
                    backdrop,
                    &elements,
                    self.working_space,
                    &self.cpu,
                    resources,
                    sum([held_bytes, layer_bytes])?,
                    control,
                    None,
                )
            } else {
                composite_timeline_input_f32_with_resources(
                    self.image.extent.width(),
                    self.image.extent.height(),
                    &elements,
                    options,
                    self.image.sampling,
                    self.working_space,
                    &self.cpu,
                    resources,
                    sum([held_bytes, layer_bytes])?,
                    control,
                    None,
                )
            }
            .map_err(composite_error)?;
            drop(elements);
            let frame_bytes = backing::<[f32; 4]>(frame.data.capacity())?;
            let mut frame = mondrian_effects::EffectFloatFrame::from_pixels_controlled(
                self.image.extent,
                scene_linear_float_format(frame.alpha),
                self.image.sampling,
                frame.data,
                &mut || checkpoint(control),
            )?;
            // Explicit conversion preserves Float emission/association rules;
            // no image representation is relabeled or coverage clamped.
            let from = frame.alpha();
            for chunk in frame.pixels_mut().chunks_mut(1024) {
                checkpoint(control)?;
                for sample in chunk {
                    *sample = mondrian_effects::convert_alpha_sample(
                        *sample,
                        from,
                        self.image.format.alpha(),
                    )?;
                }
            }
            let (_, _, _, full) = frame.into_parts();
            if self.image.roi == self.image.extent.full_frame_roi() {
                full
            } else {
                let roi = self.image.roi;
                let count = (roi.width() as usize)
                    .checked_mul(roi.height() as usize)
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                admit(resources, sum([frame_bytes, backing::<[f32; 4]>(count)?])?)?;
                let mut cropped = Vec::with_capacity(count);
                admit(
                    resources,
                    sum([frame_bytes, backing::<[f32; 4]>(cropped.capacity())?])?,
                )?;
                for y in roi.y()..roi.y() + roi.height() {
                    checkpoint(control)?;
                    let first = y as usize * self.image.extent.width() as usize + roi.x() as usize;
                    cropped.extend_from_slice(&full[first..first + roi.width() as usize]);
                }
                cropped
            }
        };
        checkpoint(control)?;
        admit(resources, backing::<[f32; 4]>(pixels.capacity())?)?;
        EffectFrameTileF32::new_with_format(
            self.image.time,
            self.image.extent,
            self.image.sampling,
            self.image.roi,
            self.frame_seed,
            self.image.format,
            pixels,
        )
        .map_err(Into::into)
    }
}

fn composite_error(error: TimelineCompositeError) -> EffectTemporalExecutionError {
    match error {
        TimelineCompositeError::FloatEffect { reason } => {
            EffectExecutionError::FloatInput { error: Box::new(reason) }.into()
        }
        TimelineCompositeError::EncodedEffect(error) => error.into(),
        error => unavailable(error.to_string()),
    }
}

fn checkpoint(
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), EffectTemporalExecutionError> {
    control.checkpoint().map_err(|reason| match reason {
        mondrian_effects::EffectProcessorStopReason::Canceled
        | mondrian_effects::EffectProcessorStopReason::FrameReplaced => {
            EffectTemporalExecutionError::Canceled
        }
        reason => EffectExecutionError::CustomProcessorStopped { reason }.into(),
    })
}

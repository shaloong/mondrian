//! Canonical recursive closure for one prepared visual frame.
//!
//! [`PreparedVisualProgram`] and [`TimelineRenderPlan`] own one Sequence
//! revision's indexed evaluation. This Module composes those per-Sequence
//! plans into the sole recursive execution closure shared by Preview and
//! Export. It owns exact nested-time projection, cycle/depth validation,
//! child-canvas and color-context binding, Transition endpoint identity, and
//! temporal nested demands. It deliberately owns no media pixels, decode
//! scheduling, Preview pending state, export encoding, or presentation.

use crate::{
    PreparedVisualMaterializationContract, PreparedVisualProgram, PreparedVisualProgramBinding,
    TimelineRenderPlan, TimelineRenderPlanElement, TimelineTemporalDemandBatch,
    TimelineTemporalSource, TimelineTransitionInputPlan,
};
use mondrian_core::timeline_data::{NestedColorProcessing, TimelineClipExecutionRef};
use mondrian_core::{
    FramePosition, Rational, Resolution, SequenceId, SequenceRevision, SourceSampleTarget,
    TimelineTime, WorkingColorSpace,
};
use mondrian_effects::{
    EffectSequentialRenderPreflight, EffectSequentialRenderScope, EffectTemporalFrameRequest,
};
use mondrian_timeline::sequence::{
    ProgramColorContext, Sequence, MAX_NESTED_SEQUENCE_RENDER_DEPTH,
};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

/// Stable index of one exact Sequence instance in a prepared frame closure.
///
/// A node identifies one execution instance, not merely one
/// `(SequenceId, frame)` value. Two placements that sample the same child
/// Sequence therefore receive distinct node IDs and instance paths even when
/// their immutable plans happen to be equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PreparedVisualFrameNodeId(u32);

impl PreparedVisualFrameNodeId {
    /// Zero-based deterministic node index within its owning closure.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) const fn from_raw_for_execution(index: u32) -> Self {
        Self(index)
    }
}

/// Whether one child sample is the placement's current value or a historical
/// value requested by a temporal Effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedVisualNestedSample {
    /// Current nested value selected by the ordinary Render Plan.
    Current,
    /// Historical/future value emitted by one exact temporal Effect request.
    Temporal(EffectTemporalFrameRequest),
    /// Late compiled-processor input. The edge's canonical parent placement
    /// retains its exact Clip-local time; its source sample is bound separately.
    ProcessorInput,
}

/// One exact edge in a nested visual instance path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PreparedVisualNestedInstanceStep {
    /// Parent placement, including ordinary or Transition-endpoint identity.
    pub placement: TimelineClipExecutionRef,
    /// Current or exact temporal sample role.
    pub sample: PreparedVisualNestedSample,
}

/// Consumer-owned execution preparation attached to one canonical frame node.
///
/// The renderer fixes the plan and temporal demand set before the node enters
/// the recursive closure. `payload` lets Preview and Export retain their own
/// execution-admission evidence. Evidence that depends on exact child bindings
/// is finalized atomically through [`PreparedVisualFrameClosure::try_map_payload`]
/// after canonical recursion, without interpreting nesting a second time.
#[derive(Debug, Clone)]
pub struct PreparedVisualFrameEvaluation<T> {
    frame: crate::PreparedTimelineFrameExecution,
    payload: T,
}

impl<T> PreparedVisualFrameEvaluation<T> {
    /// Bind one evaluated per-Sequence plan to its temporal demands and
    /// consumer-owned execution evidence.
    pub fn new(frame: crate::PreparedTimelineFrameExecution, payload: T) -> Self {
        Self { frame, payload }
    }

    /// Evaluated per-Sequence Render Plan.
    pub const fn plan(&self) -> &TimelineRenderPlan {
        self.frame.execution_plan()
    }

    /// Temporal source batches removed from the ordinary compositing plan.
    pub fn temporal_batches(&self) -> &[TimelineTemporalDemandBatch] {
        self.frame.batches()
    }

    /// File inputs retained until their producer supplies an actual image domain.
    pub fn temporal_media_inputs(&self) -> &[crate::PreparedTimelineTemporalMediaInput] {
        self.frame.temporal_media_inputs()
    }

    /// Original generated-title values, retained before source crops are ready.
    pub fn temporal_title_inputs(&self) -> &[crate::PreparedTimelineTemporalTitleInput] {
        self.frame.temporal_title_inputs()
    }

    /// True until every file-backed temporal input has an admitted batch.
    pub fn has_unbound_temporal_media(&self) -> bool {
        self.frame.has_unbound_temporal_media()
    }

    pub(crate) fn has_unbound_temporal_sources(&self) -> bool {
        self.frame.has_unbound_temporal_sources()
    }

    /// Exact originating request, including its cancellation authority.
    pub const fn execution_request(&self) -> &crate::TimelineFrameExecutionRequest {
        self.frame.request()
    }

    /// Consumer-owned execution evidence.
    pub const fn payload(&self) -> &T {
        &self.payload
    }

    fn with_payload<U>(self, payload: U) -> PreparedVisualFrameEvaluation<U> {
        PreparedVisualFrameEvaluation { frame: self.frame, payload }
    }
}

/// Policy for resolving every nested Sequence's execution canvas.
///
/// The root canvas is always explicit in [`PreparedVisualFrameClosureRequest`].
/// Export keeps nested Sequences at authored resolution. Preview applies the
/// same machine/runtime divisor to each child's own authored Preview scale;
/// it never inherits the parent's raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedVisualChildCanvasPolicy {
    /// Preserve every child's authored Sequence raster.
    Authored,
    /// Apply authored Preview scale and one non-zero runtime divisor.
    PreviewScaled {
        /// Runtime dimension divisor, currently 1, 2, or 4.
        runtime_dimension_divisor: NonZeroU32,
    },
}

impl PreparedVisualChildCanvasPolicy {
    /// Construct the Preview policy from a validated non-zero divisor.
    pub fn preview_scaled(
        runtime_dimension_divisor: u32,
    ) -> Result<Self, PreparedVisualFrameClosureError> {
        let runtime_dimension_divisor = NonZeroU32::new(runtime_dimension_divisor)
            .ok_or(PreparedVisualFrameClosureError::InvalidPreviewDimensionDivisor)?;
        Ok(Self::PreviewScaled { runtime_dimension_divisor })
    }

    /// Resolve a frozen child's raster through the same policy used by the
    /// canonical frame closure. Metadata capture must not invent a second
    /// Preview scale or rounding rule.
    pub fn child_resolution(
        self,
        sequence_id: SequenceId,
        materialization: PreparedVisualMaterializationContract,
    ) -> Result<Resolution, PreparedVisualFrameClosureError> {
        let logical = materialization.author_resolution();
        let resolution = match self {
            Self::Authored => logical,
            Self::PreviewScaled { runtime_dimension_divisor } => {
                let authored_scale = normalize_preview_resolution_scale(
                    materialization.authored_preview_resolution_scale(),
                );
                let divisor = runtime_dimension_divisor.get();
                Resolution {
                    width: ((logical.width as f32 * authored_scale).round() as u32)
                        .max(1)
                        .div_ceil(divisor),
                    height: ((logical.height as f32 * authored_scale).round() as u32)
                        .max(1)
                        .div_ceil(divisor),
                }
            }
        };
        validate_resolution(sequence_id, resolution)?;
        Ok(resolution)
    }

    pub(crate) fn child_image_domain(
        self,
        child: &PreparedVisualProgram,
    ) -> Result<
        (
            mondrian_effects::EffectFrameExtent,
            mondrian_core::ImageSampling,
        ),
        PreparedVisualFrameClosureError,
    > {
        let contract = child.materialization_contract();
        let resolution = self.child_resolution(child.sequence_id(), contract)?;
        let sampling = contract.image_sampling(resolution).map_err(|error| {
            PreparedVisualFrameClosureError::ProgramResolution {
                sequence_id: child.sequence_id(),
                reason: error.to_string(),
            }
        })?;
        Ok((
            mondrian_effects::EffectFrameExtent::new(resolution.width, resolution.height),
            sampling,
        ))
    }
}

/// Complete root request for one canonical recursive visual closure.
pub struct PreparedVisualFrameClosureRequest<'a> {
    /// Root Sequence snapshot.
    pub root_sequence: &'a Sequence,
    /// Reachable Sequence snapshots available to nested lookup.
    pub sequences: &'a [Sequence],
    /// Exact nonnegative root sample on the frame or doubled field grid.
    pub root_position: FramePosition,
    /// Explicit root execution/output raster.
    pub root_resolution: Resolution,
    /// Exact root Program color context.
    pub root_color_context: ProgramColorContext,
    /// Child canvas policy selected by the consumer.
    pub child_canvas_policy: PreparedVisualChildCanvasPolicy,
}

/// One exact nested edge emitted by the canonical recursive closure.
#[derive(Debug, Clone)]
pub struct PreparedVisualNestedBinding {
    parent: PreparedVisualFrameNodeId,
    child: PreparedVisualFrameNodeId,
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
    source_sample: SourceSampleTarget,
    parent_working_color_space: WorkingColorSpace,
    child_working_color_space: WorkingColorSpace,
}

impl PreparedVisualNestedBinding {
    /// Parent node containing the nested placement or temporal source.
    pub const fn parent(&self) -> PreparedVisualFrameNodeId {
        self.parent
    }

    /// Exact child execution instance.
    pub const fn child(&self) -> PreparedVisualFrameNodeId {
        self.child
    }

    /// Parent placement, including Transition endpoint identity.
    pub const fn placement(&self) -> TimelineClipExecutionRef {
        self.placement
    }

    /// Current or temporal role of this sample.
    pub const fn sample(&self) -> PreparedVisualNestedSample {
        self.sample
    }

    /// Exact child-local sample contract before projection to the child Evaluation Grid.
    pub const fn source_sample(&self) -> SourceSampleTarget {
        self.source_sample
    }

    /// Working space produced by the parent node.
    pub const fn parent_working_color_space(&self) -> WorkingColorSpace {
        self.parent_working_color_space
    }

    /// Working space in which the child node is evaluated.
    pub const fn child_working_color_space(&self) -> WorkingColorSpace {
        self.child_working_color_space
    }
}

/// One prepared Sequence instance in the recursive frame closure.
#[derive(Debug, Clone)]
pub struct PreparedVisualFrameNode<T> {
    id: PreparedVisualFrameNodeId,
    program: Arc<PreparedVisualProgram>,
    sequence_id: SequenceId,
    sequence_revision: SequenceRevision,
    position: FramePosition,
    time: TimelineTime,
    materialization: PreparedVisualMaterializationContract,
    execution_resolution: Resolution,
    color_context: ProgramColorContext,
    instance_path: Arc<[PreparedVisualNestedInstanceStep]>,
    evaluation: PreparedVisualFrameEvaluation<T>,
    bindings: Vec<PreparedVisualNestedBinding>,
    binding_index: HashMap<PreparedVisualNestedBindingKey, PreparedVisualFrameNodeId>,
}

impl<T> PreparedVisualFrameNode<T> {
    /// Closure-local node identity.
    pub const fn id(&self) -> PreparedVisualFrameNodeId {
        self.id
    }

    /// Exact immutable Sequence execution program bound before evaluation.
    pub const fn program(&self) -> &Arc<PreparedVisualProgram> {
        &self.program
    }

    /// Sequence snapshot identity.
    pub const fn sequence_id(&self) -> SequenceId {
        self.sequence_id
    }

    /// Exact conservative Sequence author revision.
    pub const fn sequence_revision(&self) -> SequenceRevision {
        self.sequence_revision
    }

    /// Projected frame on this Sequence's Evaluation Grid.
    pub const fn frame(&self) -> i64 {
        self.position.frame
    }

    /// Exact frame-grid or doubled-field-grid evaluation coordinate.
    pub const fn position(&self) -> FramePosition {
        self.position
    }

    /// Exact Sequence-local sample time represented by `frame`.
    pub const fn time(&self) -> TimelineTime {
        self.time
    }

    /// Sequence's authored logical raster.
    pub const fn author_resolution(&self) -> Resolution {
        self.materialization.author_resolution()
    }

    /// Static canvas/title facts frozen with this node's exact Program.
    pub const fn materialization_contract(&self) -> PreparedVisualMaterializationContract {
        self.materialization
    }

    /// Sequence-local Basic Title safe-area margin.
    pub const fn title_safe_margin(&self) -> f32 {
        self.materialization.title_safe_margin()
    }

    /// Consumer-selected execution raster for this node.
    pub const fn execution_resolution(&self) -> Resolution {
        self.execution_resolution
    }

    /// Exact nested/root color context fixed before materialization.
    pub const fn color_context(&self) -> &ProgramColorContext {
        &self.color_context
    }

    /// Exact placement/sample path. Root has an empty path.
    pub fn instance_path(&self) -> &[PreparedVisualNestedInstanceStep] {
        &self.instance_path
    }

    /// The stable placement path for stateful processing of current samples.
    /// A temporal or late processor input is outside the output schedule.
    pub fn sequential_render_scope(&self) -> Option<EffectSequentialRenderScope> {
        self.is_current_sample().then(|| {
            EffectSequentialRenderScope::from_nested_placements(
                self.instance_path.iter().map(|step| step.placement),
            )
        })
    }

    /// Admit this node to the CPU compositor. Only current placement samples
    /// can enter the ordered schedule, either during preflight or execution.
    pub fn admit_cpu_compositing(
        &self,
        scratch: &crate::TimelineCompositeScratch,
        preflight: Option<&mut EffectSequentialRenderPreflight>,
    ) -> Result<crate::TimelineCpuCompositeAdmission, crate::TimelineCompositeError> {
        let plan = self.evaluation.plan();
        if (preflight.is_some() || scratch.has_sequential_render())
            && let Some(scope) = self.sequential_render_scope()
        {
            return match preflight {
                Some(preflight) => {
                    crate::preflight_timeline_cpu_sequential_render(plan, preflight, &scope)
                }
                None => scratch.admit_cpu_render_plan(plan, &scope),
            };
        }
        crate::admit_timeline_render_plan_for_cpu_compositor(plan)
    }

    /// Whether this node contributes to the current sample through current
    /// placements all the way from the root.
    pub fn is_current_sample(&self) -> bool {
        self.instance_path
            .iter()
            .all(|step| step.sample == PreparedVisualNestedSample::Current)
    }

    /// Per-Sequence plan, temporal demands, and consumer evidence.
    pub const fn evaluation(&self) -> &PreparedVisualFrameEvaluation<T> {
        &self.evaluation
    }

    /// Deterministically ordered child bindings emitted by this node.
    pub fn bindings(&self) -> &[PreparedVisualNestedBinding] {
        &self.bindings
    }

    /// Resolve an exact current or temporal nested child.
    pub fn nested_child(
        &self,
        placement: TimelineClipExecutionRef,
        sample: PreparedVisualNestedSample,
    ) -> Option<PreparedVisualFrameNodeId> {
        self.binding_index
            .get(&PreparedVisualNestedBindingKey { placement, sample })
            .copied()
    }

    fn with_payload<U>(self, payload: U) -> PreparedVisualFrameNode<U> {
        PreparedVisualFrameNode {
            id: self.id,
            program: self.program,
            sequence_id: self.sequence_id,
            sequence_revision: self.sequence_revision,
            position: self.position,
            time: self.time,
            materialization: self.materialization,
            execution_resolution: self.execution_resolution,
            color_context: self.color_context,
            instance_path: self.instance_path,
            evaluation: self.evaluation.with_payload(payload),
            bindings: self.bindings,
            binding_index: self.binding_index,
        }
    }
}

/// Read-only source addressing projected from an already prepared frame node.
///
/// This retains its original Program, clocks, geometry, color and instance path,
/// without duplicating the evaluated plan or lending an execution Session. The
/// dispatched job still supplies cancellation, source ownership and the bank.
#[derive(Debug, Clone)]
pub struct PreparedVisualFrameSourceContext {
    program: Arc<PreparedVisualProgram>,
    request: crate::TimelineFrameExecutionRequest,
    position: FramePosition,
    materialization: PreparedVisualMaterializationContract,
    execution_resolution: Resolution,
    color_context: ProgramColorContext,
    instance_path: Arc<[PreparedVisualNestedInstanceStep]>,
}

impl<T> PreparedVisualFrameNode<T> {
    /// Retain only this canonical node's source addressing, not its plan/payload.
    pub fn source_context(&self) -> PreparedVisualFrameSourceContext {
        PreparedVisualFrameSourceContext {
            program: Arc::clone(&self.program),
            request: self.evaluation.execution_request().clone(),
            position: self.position,
            materialization: self.materialization,
            execution_resolution: self.execution_resolution,
            color_context: self.color_context.clone(),
            instance_path: Arc::clone(&self.instance_path),
        }
    }
}

impl PreparedVisualFrameSourceContext {
    /// Original immutable compiler owner.
    pub const fn program(&self) -> &Arc<PreparedVisualProgram> {
        &self.program
    }

    /// Original semantic request; the dispatched job supplies live authority.
    pub const fn execution_request(&self) -> &crate::TimelineFrameExecutionRequest {
        &self.request
    }

    /// Exact selected frame or field grid coordinate.
    pub const fn position(&self) -> FramePosition {
        self.position
    }

    /// Original owner canvas, sampling and title facts.
    pub const fn materialization_contract(&self) -> PreparedVisualMaterializationContract {
        self.materialization
    }

    /// Original logical owner raster.
    pub const fn author_resolution(&self) -> Resolution {
        self.materialization.author_resolution()
    }

    /// Materialized source raster selected by the original closure.
    pub const fn execution_resolution(&self) -> Resolution {
        self.execution_resolution
    }

    /// Original color policy and working-space boundary.
    pub const fn color_context(&self) -> &ProgramColorContext {
        &self.color_context
    }

    /// Canonical nesting edges; never a replacement scheduling identity.
    pub fn instance_path(&self) -> &[PreparedVisualNestedInstanceStep] {
        &self.instance_path
    }

    /// Verify a late processor-input descendant against the original owner's
    /// frozen child definitions. This checks lineage, Program, raster and color;
    /// the caller still verifies its Clip plan's exact frame and source facts.
    pub fn validate_processor_input_descendant(
        &self,
        child: &Self,
        policy: PreparedVisualChildCanvasPolicy,
        mut resolve: impl FnMut(SequenceId) -> Result<Option<Arc<PreparedVisualProgram>>, String>,
    ) -> Result<(), String> {
        if !child.instance_path().starts_with(self.instance_path()) {
            return Err("child source path belongs to another original instance".into());
        }
        let suffix = &child.instance_path()[self.instance_path().len()..];
        if !suffix
            .first()
            .is_some_and(|step| step.sample == PreparedVisualNestedSample::ProcessorInput)
        {
            return Err("child source has no original runtime-input edge".into());
        }
        let mut program = Arc::clone(&self.program);
        let mut color = self.color_context.clone();
        let mut resolution = self.execution_resolution;
        for step in suffix {
            let mondrian_timeline::clip::ClipContent::NestedSequence {
                sequence_id,
                color_processing,
            } = program.schedule().clip_content(step.placement).map_err(|e| e.to_string())?
            else {
                return Err("child source path changed its original content".into());
            };
            let next = resolve(*sequence_id)?
                .ok_or_else(|| "child Program was not captured by the original owner".to_owned())?;
            color = next
                .nested_render_color_context(&color, *color_processing)
                .map_err(|e| e.to_string())?;
            resolution = policy
                .child_resolution(next.sequence_id(), next.materialization_contract())
                .map_err(|e| e.to_string())?;
            program = next;
        }
        if !Arc::ptr_eq(&program, child.program())
            || resolution != child.execution_resolution()
            || color.media_input(false) != child.color_context().media_input(false)
            || color.media_input(true) != child.color_context().media_input(true)
        {
            return Err("child source changed its frozen Program, raster or color domain".into());
        }
        Ok(())
    }
}

/// Immutable recursive closure consumed by Preview or Export materialization.
#[derive(Debug, Clone)]
pub struct PreparedVisualFrameClosure<T> {
    root: PreparedVisualFrameNodeId,
    nodes: Vec<PreparedVisualFrameNode<T>>,
}

impl<T> PreparedVisualFrameClosure<T> {
    /// Exact root node.
    pub const fn root(&self) -> PreparedVisualFrameNodeId {
        self.root
    }

    /// Number of distinct execution instances. Equal Sequence/frame samples
    /// reached through different placements remain distinct nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the closure contains no nodes. A valid closure is never empty.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Resolve one closure-local node ID.
    pub fn node(&self, id: PreparedVisualFrameNodeId) -> Option<&PreparedVisualFrameNode<T>> {
        self.nodes.get(id.index())
    }

    /// Deterministic pre-order node sequence.
    pub fn nodes(&self) -> &[PreparedVisualFrameNode<T>] {
        &self.nodes
    }

    /// Classify the frozen current and prepared temporal graphs for separate
    /// CPU instances. Callers still admit their own payload routes, processor
    /// callbacks and resource needs before running frames together.
    pub fn permits_independent_cpu_owners(&self) -> bool {
        self.nodes.iter().all(|node| {
            let frame = node.evaluation();
            !frame.has_unbound_temporal_sources()
                && crate::timeline_composite::timeline_plan_permits_independent_cpu_owners(
                    frame.plan(),
                )
                && frame
                    .temporal_batches()
                    .iter()
                    .all(|batch| batch.graph().permits_independent_cpu_owners())
        })
    }

    /// Bind each temporal file Clip to its actual selected CPU image plane.
    /// This is preparation only: root/child canvases, evaluation times, instance
    /// paths and cancellation authority are never changed. The transactional
    /// update changes only frame metadata; it duplicates no source pixels.
    /// The source set is already frozen. Binding adds no source work; consumers
    /// validate all Ready source domains and admit pixel coverage before DSP.
    pub fn bind_temporal_media_image_domains(
        &mut self,
        mut image_domain: impl FnMut(
            &PreparedVisualFrameNode<T>,
            &crate::PreparedTimelineTemporalMediaInput,
        ) -> Result<
            (
                mondrian_effects::EffectFrameExtent,
                mondrian_core::ImageSampling,
            ),
            crate::TimelineTemporalPreparationError,
        >,
    ) -> Result<(), crate::TimelineTemporalPreparationError> {
        if !self.nodes.iter().any(|node| node.evaluation.has_unbound_temporal_media()) {
            return Ok(());
        }
        let mut frames = Vec::new();
        for (index, original) in self.nodes.iter().enumerate() {
            if !original.evaluation.has_unbound_temporal_media() {
                continue;
            }
            frames.push((
                index,
                original
                    .evaluation
                    .frame
                    .bind_temporal_media_image_domains(|batch| image_domain(original, batch))?,
            ));
        }
        for (index, frame) in frames {
            self.nodes[index].evaluation.frame = frame;
        }
        Ok(())
    }

    /// Bind an already-ready original title wave on every node transactionally.
    /// This does not retain pixels, reevaluate time, or change root/child clocks.
    pub fn bind_temporal_title_images(
        &mut self,
        mut rasters: impl FnMut(
            &PreparedVisualFrameNode<T>,
            &crate::PreparedTimelineTemporalTitleInput,
        ) -> Result<
            Vec<crate::BasicTitleRasterFrame>,
            crate::TimelineTemporalPreparationError,
        >,
    ) -> Result<(), crate::TimelineTemporalPreparationError> {
        let mut frames = Vec::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if node.evaluation.temporal_title_inputs().is_empty() {
                continue;
            }
            let frame = node.evaluation.frame.bind_temporal_title_images(
                node.color_context().working_color_space(),
                |input| rasters(node, input),
            )?;
            frames.push((index, frame));
        }
        for (index, frame) in frames {
            self.nodes[index].evaluation.frame = frame;
        }
        Ok(())
    }

    /// Replace every consumer payload after the complete recursive closure and
    /// all exact child bindings have been frozen.
    ///
    /// The mapper may inspect this immutable closure to derive evidence that
    /// depends on canonical child identity or materialization raster. Mapping
    /// is all-or-nothing: an error returns no partially transformed closure.
    pub fn try_map_payload<U, E>(
        self,
        mut map: impl FnMut(&PreparedVisualFrameNode<T>, &PreparedVisualFrameClosure<T>) -> Result<U, E>,
    ) -> Result<PreparedVisualFrameClosure<U>, E> {
        let mapped =
            self.nodes.iter().map(|node| map(node, &self)).collect::<Result<Vec<_>, E>>()?;
        let nodes = self
            .nodes
            .into_iter()
            .zip(mapped)
            .map(|(node, payload)| node.with_payload(payload))
            .collect();
        Ok(PreparedVisualFrameClosure { root: self.root, nodes })
    }

    /// Conservatively bound the active CPU bytes required while materializing
    /// this complete closure into float working frames.
    ///
    /// The bound counts one full RGBA32F output for every distinct prepared
    /// instance because a parent may retain already-materialized siblings
    /// until its composite runs. It additionally reserves four canvases at
    /// the largest node extent for the compositor's proven worst case
    /// (output, both Cross Dissolve endpoints, and one Effect result).
    /// CPU-root consumers must admit this value against the same owner-scoped
    /// active-byte grant used by [`crate::TimelineCompositeScratch`]. Consumers
    /// that defer the root backend may first admit only CPU child materialization
    /// using [`Self::conservative_cpu_nested_materialization_active_bytes`].
    pub fn conservative_cpu_materialization_active_bytes(
        &self,
    ) -> Result<u64, PreparedVisualFrameClosureError> {
        self.cpu_materialization_active_bytes(true)
    }

    /// Bound CPU child materialization while leaving the root as an unrendered plan.
    ///
    /// Preview resolves nested CPU outputs before selecting the root backend.
    /// This counts every child output and the same worst-case child scratch as
    /// full CPU materialization, but no hypothetical root CPU canvas. A caller
    /// that later executes the root on CPU must separately admit the complete
    /// closure estimate against its current owner grant before allocating pixels.
    pub fn conservative_cpu_nested_materialization_active_bytes(
        &self,
    ) -> Result<u64, PreparedVisualFrameClosureError> {
        self.cpu_materialization_active_bytes(false)
    }

    fn cpu_materialization_active_bytes(
        &self,
        include_root: bool,
    ) -> Result<u64, PreparedVisualFrameClosureError> {
        const FLOAT_PIXEL_BYTES: u64 = std::mem::size_of::<[f32; 4]>() as u64;
        const WORST_LOCAL_COMPOSITOR_CANVASES: u64 = 4;

        let mut retained_outputs = 0_u64;
        let mut largest_local_work = 0_u64;
        for node in &self.nodes {
            for element in &node.evaluation.plan().elements {
                if let TimelineRenderPlanElement::RegisteredTransition(plan) = element {
                    let bytes = u64::try_from(plan.retained_bytes_estimate()).map_err(|_| {
                        PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow
                    })?;
                    retained_outputs = retained_outputs.checked_add(bytes).ok_or(
                        PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow,
                    )?;
                }
            }
            let mut largest_output = 0_u64;
            let mut temporal_outputs = 0_u64;
            // Temporal images are CPU values even when root compositing is
            // deferred to GPU. Their Clip plane can exceed the node canvas.
            for batch in node.evaluation.temporal_batches() {
                let extent = batch.execution_request().frame_extent();
                let bytes = u64::from(extent.width())
                    .checked_mul(u64::from(extent.height()))
                    .and_then(|pixels| pixels.checked_mul(FLOAT_PIXEL_BYTES))
                    .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)?;
                temporal_outputs = temporal_outputs
                    .checked_add(bytes)
                    .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)?;
                largest_output = largest_output.max(bytes);
            }
            // Source tiles of one node are prepared together; child tiles have
            // retired by the time a parent materializes its own batch.
            if include_root || node.id != self.root {
                let resolution = node.execution_resolution;
                let bytes = u64::from(resolution.width)
                    .checked_mul(u64::from(resolution.height))
                    .and_then(|pixels| pixels.checked_mul(FLOAT_PIXEL_BYTES))
                    .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)?;
                retained_outputs = retained_outputs
                    .checked_add(bytes)
                    .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)?;
                largest_output = largest_output.max(bytes);
            }
            let local_work = largest_output
                .checked_mul(WORST_LOCAL_COMPOSITOR_CANVASES)
                .and_then(|bytes| bytes.checked_add(temporal_outputs))
                .and_then(|bytes| bytes.checked_add(node.evaluation.frame.source_coverage_bytes()))
                .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)?;
            largest_local_work = largest_local_work.max(local_work);
        }
        retained_outputs
            .checked_add(largest_local_work)
            .ok_or(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PreparedVisualNestedBindingKey {
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
}

#[derive(Debug, Clone, Copy)]
struct NestedDemand {
    placement: TimelineClipExecutionRef,
    sample: PreparedVisualNestedSample,
    sequence_id: SequenceId,
    source_sample: SourceSampleTarget,
    color_processing: NestedColorProcessing,
}

/// Build the sole recursive visual closure for one root picture sample.
///
/// `resolve_program` binds each distinct Sequence snapshot to exactly one
/// immutable Program. The Program identity, revision, and conservative author
/// fingerprint are validated before `evaluate` can observe it.
///
/// `evaluate` receives no raw Sequence and may only lower the already prepared
/// Program for the exact frame/field position, execution raster, color context, and normalized
/// authored Preview scale supplied here. It may attach consumer-specific
/// evidence that is local to this node, but must not recurse. Evidence that
/// needs canonical child bindings is finalized later through
/// [`PreparedVisualFrameClosure::try_map_payload`]. Nested lookup and every
/// child request are issued only by this function.
pub fn prepare_visual_frame_closure<T>(
    request: PreparedVisualFrameClosureRequest<'_>,
    mut resolve_program: impl FnMut(&Sequence) -> Result<Arc<PreparedVisualProgram>, String>,
    evaluate: impl FnMut(
        &Arc<PreparedVisualProgram>,
        FramePosition,
        Resolution,
        &ProgramColorContext,
        f32,
    ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
    prepare_bound_visual_frame_closure(
        request,
        |sequence| {
            let program = resolve_program(sequence)?;
            PreparedVisualProgramBinding::checked(sequence, program)
                .map_err(|error| error.to_string())
        },
        evaluate,
    )
}

/// Build the recursive visual closure from Programs already certified against
/// one immutable author snapshot.
///
/// Unlike [`prepare_visual_frame_closure`], this Interface performs no
/// canonical author serialization. Binding creation already proved the
/// complete author fingerprint; this builder retains exact Program identity
/// and Sequence revision checks.
pub fn prepare_bound_visual_frame_closure<T>(
    request: PreparedVisualFrameClosureRequest<'_>,
    mut resolve_program: impl FnMut(&Sequence) -> Result<PreparedVisualProgramBinding, String>,
    evaluate: impl FnMut(
        &Arc<PreparedVisualProgram>,
        FramePosition,
        Resolution,
        &ProgramColorContext,
        f32,
    ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
    if request.root_position.frame < 0 {
        return Err(PreparedVisualFrameClosureError::NegativeRootFrame {
            frame: request.root_position.frame,
        });
    }
    validate_resolution(request.root_sequence.id, request.root_resolution)?;
    let mut sequence_index = HashMap::with_capacity(request.sequences.len().saturating_add(1));
    for sequence in request.sequences {
        if sequence_index.insert(sequence.id, sequence).is_some() {
            return Err(PreparedVisualFrameClosureError::DuplicateSequenceIdentity {
                sequence_id: sequence.id,
            });
        }
    }
    match sequence_index.get(&request.root_sequence.id).copied() {
        Some(indexed_root) if !std::ptr::eq(indexed_root, request.root_sequence) => {
            return Err(PreparedVisualFrameClosureError::DuplicateSequenceIdentity {
                sequence_id: request.root_sequence.id,
            });
        }
        Some(_) => {}
        None => {
            sequence_index.insert(request.root_sequence.id, request.root_sequence);
        }
    }

    prepare_visual_frame_closure_from_programs(
        request.root_sequence.id,
        request.root_position,
        request.root_resolution,
        request.root_color_context,
        request.child_canvas_policy,
        |id| {
            let Some(sequence) = sequence_index.get(&id).copied() else {
                return Ok(None);
            };
            let binding = resolve_program(sequence).map_err(|reason| {
                PreparedVisualFrameClosureError::ProgramResolution { sequence_id: id, reason }
            })?;
            binding.validate_for_sequence(sequence).map_err(|error| {
                PreparedVisualFrameClosureError::ProgramResolution {
                    sequence_id: id,
                    reason: error.to_string(),
                }
            })?;
            Ok(Some(Arc::clone(binding.program())))
        },
        evaluate,
    )
}

/// Evaluate a sample using only Programs already pinned by range admission.
/// The resolver supplies those exact Programs, without accessing live author
/// state or consulting the live Effect registry on the execution thread.
pub(crate) fn prepare_visual_frame_closure_from_programs<T>(
    root_sequence_id: SequenceId,
    position: FramePosition,
    resolution: Resolution,
    color: ProgramColorContext,
    child_canvas_policy: PreparedVisualChildCanvasPolicy,
    mut resolve_program: impl FnMut(
        SequenceId,
    ) -> Result<
        Option<Arc<PreparedVisualProgram>>,
        PreparedVisualFrameClosureError,
    >,
    mut evaluate: impl FnMut(
        &Arc<PreparedVisualProgram>,
        FramePosition,
        Resolution,
        &ProgramColorContext,
        f32,
    ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
    if position.frame < 0 {
        return Err(PreparedVisualFrameClosureError::NegativeRootFrame { frame: position.frame });
    }
    let mut builder = PreparedVisualFrameClosureBuilder {
        child_canvas_policy,
        resolve_program: &mut resolve_program,
        evaluate: &mut evaluate,
        programs: HashMap::new(),
        nodes: Vec::new(),
        active_path: Vec::new(),
    };
    let root = builder.prepare_node(
        root_sequence_id,
        position,
        resolution,
        color,
        Arc::from([]),
        0,
    )?;
    Ok(PreparedVisualFrameClosure { root, nodes: builder.nodes })
}

/// Prepare a runtime-requested child through the same canonical closure builder.
/// The original parent supplies clocks, color and instance ancestry. The caller
/// resolves only its already frozen Programs and freezes source data separately;
/// this function never executes a pixel graph or borrows a rendering Session.
#[allow(clippy::too_many_arguments)]
pub fn prepare_nested_visual_frame_closure<T>(
    parent: &PreparedVisualFrameSourceContext,
    placement: mondrian_core::timeline_data::TimelineClipExecutionRef,
    source: &crate::TimelineTemporalSource,
    sample: PreparedVisualNestedSample,
    child_canvas_policy: PreparedVisualChildCanvasPolicy,
    mut resolve_program: impl FnMut(SequenceId) -> Result<Option<Arc<PreparedVisualProgram>>, String>,
    mut evaluate: impl FnMut(
        &Arc<PreparedVisualProgram>,
        FramePosition,
        Resolution,
        &ProgramColorContext,
        f32,
    ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
) -> Result<PreparedVisualFrameClosure<T>, PreparedVisualFrameClosureError> {
    let parent_id = parent.program().sequence_id();
    let crate::TimelineTemporalSource::NestedSequence {
        sequence_id,
        source_sample,
        color_processing,
    } = *source
    else {
        return Err(PreparedVisualFrameClosureError::ProgramResolution {
            sequence_id: parent_id,
            reason: "runtime child requires an original nested source".into(),
        });
    };
    if placement.sequence_id != parent_id
        || placement.sequence_revision != parent.program().sequence_revision()
    {
        return Err(PreparedVisualFrameClosureError::ProgramResolution {
            sequence_id: parent_id,
            reason: "runtime child placement differs from its original parent Program".into(),
        });
    }
    let mut ancestors: Vec<_> =
        parent.instance_path().iter().map(|step| step.placement.sequence_id).collect();
    ancestors.push(parent_id);
    if let Some(start) = ancestors.iter().position(|id| *id == sequence_id) {
        let mut path = ancestors[start..].to_vec();
        path.push(sequence_id);
        return Err(PreparedVisualFrameClosureError::Cycle { path });
    }
    let child = resolve_program(sequence_id)
        .map_err(
            |reason| PreparedVisualFrameClosureError::ProgramResolution { sequence_id, reason },
        )?
        .ok_or(PreparedVisualFrameClosureError::MissingNestedSequence {
            parent_sequence_id: parent_id,
            nested_sequence_id: sequence_id,
            placement: Box::new(placement),
        })?;
    if child.sequence_id() != sequence_id {
        return Err(PreparedVisualFrameClosureError::ProgramResolution {
            sequence_id,
            reason: "frozen child resolver changed Sequence identity".into(),
        });
    }
    let resolution = child_canvas_policy
        .child_resolution(child.sequence_id(), child.materialization_contract())?;
    let position = nested_visual_position(
        source_sample,
        child.evaluation_time_base(),
        parent.position().time_base != parent.program().evaluation_time_base(),
    )
    .map_err(
        |reason| PreparedVisualFrameClosureError::NestedTimeProjection {
            parent_sequence_id: parent_id,
            nested_sequence_id: child.sequence_id(),
            placement: Box::new(placement),
            source_time: source_sample.time(),
            reason,
        },
    )?;
    if position.frame < 0 {
        return Err(PreparedVisualFrameClosureError::InsufficientNestedHandle {
            parent_sequence_id: parent_id,
            nested_sequence_id: child.sequence_id(),
            placement: Box::new(placement),
            source_time: source_sample.time(),
        });
    }
    let color = child
        .nested_render_color_context(parent.color_context(), color_processing)
        .map_err(|error| PreparedVisualFrameClosureError::ColorContext {
            parent_sequence_id: parent_id,
            nested_sequence_id: child.sequence_id(),
            reason: error.to_string(),
        })?;
    let mut path = parent.instance_path().to_vec();
    path.push(PreparedVisualNestedInstanceStep { placement, sample });
    let mut frozen_resolver = |id| {
        resolve_program(id).map_err(
            |reason| PreparedVisualFrameClosureError::ProgramResolution { sequence_id: id, reason },
        )
    };
    let mut builder = PreparedVisualFrameClosureBuilder {
        child_canvas_policy,
        resolve_program: &mut frozen_resolver,
        evaluate: &mut evaluate,
        programs: HashMap::from([(child.sequence_id(), Arc::clone(&child))]),
        nodes: Vec::new(),
        active_path: ancestors,
    };
    let root = builder.prepare_node(
        child.sequence_id(),
        position,
        resolution,
        color,
        Arc::from(path),
        parent.instance_path().len().saturating_add(1),
    )?;
    Ok(PreparedVisualFrameClosure { root, nodes: builder.nodes })
}

struct PreparedVisualFrameClosureBuilder<'a, T, Evaluate> {
    child_canvas_policy: PreparedVisualChildCanvasPolicy,
    resolve_program: &'a mut dyn FnMut(
        SequenceId,
    ) -> Result<
        Option<Arc<PreparedVisualProgram>>,
        PreparedVisualFrameClosureError,
    >,
    evaluate: &'a mut Evaluate,
    programs: HashMap<SequenceId, Arc<PreparedVisualProgram>>,
    nodes: Vec<PreparedVisualFrameNode<T>>,
    active_path: Vec<SequenceId>,
}

impl<'a, T, Evaluate> PreparedVisualFrameClosureBuilder<'a, T, Evaluate>
where
    Evaluate: FnMut(
        &Arc<PreparedVisualProgram>,
        FramePosition,
        Resolution,
        &ProgramColorContext,
        f32,
    ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
{
    #[allow(clippy::too_many_arguments)]
    fn prepare_node(
        &mut self,
        sequence_id: SequenceId,
        position: FramePosition,
        execution_resolution: Resolution,
        color_context: ProgramColorContext,
        instance_path: Arc<[PreparedVisualNestedInstanceStep]>,
        depth: usize,
    ) -> Result<PreparedVisualFrameNodeId, PreparedVisualFrameClosureError> {
        if depth > MAX_NESTED_SEQUENCE_RENDER_DEPTH {
            return Err(PreparedVisualFrameClosureError::DepthExceeded {
                sequence_id,
                maximum: MAX_NESTED_SEQUENCE_RENDER_DEPTH,
            });
        }
        if let Some(cycle_start) =
            self.active_path.iter().position(|candidate| *candidate == sequence_id)
        {
            let mut path = self.active_path[cycle_start..].to_vec();
            path.push(sequence_id);
            return Err(PreparedVisualFrameClosureError::Cycle { path });
        }
        if position.frame < 0 {
            return Err(PreparedVisualFrameClosureError::NegativeNestedFrame {
                sequence_id,
                frame: position.frame,
            });
        }
        validate_resolution(sequence_id, execution_resolution)?;
        let time = TimelineTime::from_frame_position(position).map_err(|error| {
            PreparedVisualFrameClosureError::FrameTimeProjection {
                sequence_id,
                frame: position.frame,
                reason: error.to_string(),
            }
        })?;

        self.active_path.push(sequence_id);
        let result = (|| {
            let program = self.program(sequence_id)?.ok_or_else(|| {
                PreparedVisualFrameClosureError::ProgramResolution {
                    sequence_id,
                    reason: "root Program unavailable".into(),
                }
            })?;
            let materialization = program.materialization_contract();
            let preview_resolution_scale = normalize_preview_resolution_scale(
                materialization.authored_preview_resolution_scale(),
            );
            let mut evaluation = (self.evaluate)(
                &program,
                position,
                execution_resolution,
                &color_context,
                preview_resolution_scale,
            )
            .map_err(|reason| PreparedVisualFrameClosureError::Evaluation {
                sequence_id,
                frame: position.frame,
                reason,
            })?;
            validate_evaluation(sequence_id, position, evaluation.plan())?;
            if evaluation.frame.has_unbound_temporal_nested() {
                let mut child_failure = None;
                let bound = evaluation.frame.bind_temporal_nested_image_domains(|nested| {
                    let domain = (|| {
                        let child = self.program(nested.sequence_id)?.ok_or(
                            PreparedVisualFrameClosureError::MissingNestedSequence {
                                parent_sequence_id: sequence_id,
                                nested_sequence_id: nested.sequence_id,
                                placement: Box::new(nested.placement),
                            },
                        )?;
                        self.child_canvas_policy.child_image_domain(&child)
                    })();
                    domain.map_err(|error: PreparedVisualFrameClosureError| {
                        let reason = error.to_string();
                        child_failure = Some(error);
                        crate::TimelineTemporalPreparationError::SourceSampling {
                            clip_id: nested.placement.clip_id,
                            reason,
                        }
                    })
                });
                evaluation.frame = bound.map_err(|error| {
                    child_failure.unwrap_or_else(|| PreparedVisualFrameClosureError::Evaluation {
                        sequence_id,
                        frame: position.frame,
                        reason: error.to_string(),
                    })
                })?;
            }
            // The canonical evaluator accepts the Program's frame or doubled
            // field grid. Propagate that explicit cadence even when a field
            // happens to coincide with a whole frame; source-time alignment
            // must never choose a different child grid.
            let field_sample = position.time_base != program.evaluation_time_base();
            let demands = collect_nested_demands(evaluation.plan(), evaluation.temporal_batches());
            let node_index = u32::try_from(self.nodes.len())
                .map_err(|_| PreparedVisualFrameClosureError::NodeCapacityExceeded)?;
            let id = PreparedVisualFrameNodeId(node_index);
            self.nodes.push(PreparedVisualFrameNode {
                id,
                materialization,
                sequence_revision: program.sequence_revision(),
                program,
                sequence_id,
                position,
                time,
                execution_resolution,
                color_context: color_context.clone(),
                instance_path: Arc::clone(&instance_path),
                evaluation,
                bindings: Vec::new(),
                binding_index: HashMap::new(),
            });

            for demand in demands {
                let child_id = demand.sequence_id;
                let child = self.program(child_id)?.ok_or(
                    PreparedVisualFrameClosureError::MissingNestedSequence {
                        parent_sequence_id: sequence_id,
                        nested_sequence_id: child_id,
                        placement: Box::new(demand.placement),
                    },
                )?;
                let child_resolution = self
                    .child_canvas_policy
                    .child_resolution(child_id, child.materialization_contract())?;
                if let PreparedVisualNestedSample::Temporal(effect_request) = demand.sample {
                    let extent = effect_request.frame_extent();
                    if child_resolution.width != extent.width()
                        || child_resolution.height != extent.height()
                    {
                        return Err(
                            PreparedVisualFrameClosureError::TemporalNestedExtentMismatch {
                                parent_sequence_id: sequence_id,
                                nested_sequence_id: child_id,
                                placement: Box::new(demand.placement),
                                child_resolution,
                                required_resolution: Resolution {
                                    width: extent.width(),
                                    height: extent.height(),
                                },
                            },
                        );
                    }
                }
                let child_position = nested_visual_position(
                    demand.source_sample,
                    child.evaluation_time_base(),
                    field_sample,
                )
                .map_err(|reason| {
                    PreparedVisualFrameClosureError::NestedTimeProjection {
                        parent_sequence_id: sequence_id,
                        nested_sequence_id: child_id,
                        placement: Box::new(demand.placement),
                        source_time: demand.source_sample.time(),
                        reason,
                    }
                })?;
                if child_position.frame < 0 {
                    return Err(PreparedVisualFrameClosureError::InsufficientNestedHandle {
                        parent_sequence_id: sequence_id,
                        nested_sequence_id: child_id,
                        placement: Box::new(demand.placement),
                        source_time: demand.source_sample.time(),
                    });
                }
                let child_context = child
                    .nested_render_color_context(&color_context, demand.color_processing)
                    .map_err(|error| PreparedVisualFrameClosureError::ColorContext {
                        parent_sequence_id: sequence_id,
                        nested_sequence_id: child_id,
                        reason: error.to_string(),
                    })?;
                let mut child_path = Vec::with_capacity(instance_path.len().saturating_add(1));
                child_path.extend_from_slice(&instance_path);
                child_path.push(PreparedVisualNestedInstanceStep {
                    placement: demand.placement,
                    sample: demand.sample,
                });
                let child_id = self.prepare_node(
                    child_id,
                    child_position,
                    child_resolution,
                    child_context.clone(),
                    Arc::from(child_path),
                    depth.saturating_add(1),
                )?;
                let binding = PreparedVisualNestedBinding {
                    parent: id,
                    child: child_id,
                    placement: demand.placement,
                    sample: demand.sample,
                    source_sample: demand.source_sample,
                    parent_working_color_space: color_context.working_color_space(),
                    child_working_color_space: child_context.working_color_space(),
                };
                let node = self
                    .nodes
                    .get_mut(id.index())
                    .ok_or(PreparedVisualFrameClosureError::InternalNodeMissing { node: id })?;
                let key = PreparedVisualNestedBindingKey {
                    placement: demand.placement,
                    sample: demand.sample,
                };
                if node.binding_index.insert(key, child_id).is_some() {
                    return Err(PreparedVisualFrameClosureError::DuplicateNestedBinding {
                        parent_sequence_id: sequence_id,
                        placement: Box::new(demand.placement),
                        sample: Box::new(demand.sample),
                    });
                }
                node.bindings.push(binding);
            }
            Ok(id)
        })();
        let popped = self.active_path.pop();
        debug_assert_eq!(popped, Some(sequence_id));
        result
    }

    fn program(
        &mut self,
        sequence_id: SequenceId,
    ) -> Result<Option<Arc<PreparedVisualProgram>>, PreparedVisualFrameClosureError> {
        if let Some(program) = self.programs.get(&sequence_id) {
            return Ok(Some(Arc::clone(program)));
        }
        let Some(program) = (self.resolve_program)(sequence_id)? else {
            return Ok(None);
        };
        if program.sequence_id() != sequence_id {
            return Err(PreparedVisualFrameClosureError::ProgramResolution {
                sequence_id,
                reason: "frozen resolver changed Sequence identity".into(),
            });
        }
        self.programs.insert(sequence_id, Arc::clone(&program));
        Ok(Some(program))
    }
}

fn validate_evaluation(
    sequence_id: SequenceId,
    position: FramePosition,
    plan: &TimelineRenderPlan,
) -> Result<(), PreparedVisualFrameClosureError> {
    if plan.position.frame != position.frame {
        return Err(PreparedVisualFrameClosureError::EvaluationFrameMismatch {
            sequence_id,
            requested: position.frame,
            evaluated: plan.position.frame,
        });
    }
    if plan.position.time_base != position.time_base {
        return Err(PreparedVisualFrameClosureError::EvaluationGridMismatch {
            sequence_id,
            expected: position.time_base,
            evaluated: plan.position.time_base,
        });
    }
    Ok(())
}

pub(crate) fn nested_visual_position(
    target: SourceSampleTarget,
    time_base: Rational,
    field_sample: bool,
) -> Result<FramePosition, String> {
    let rate = Rational::new(time_base.den, time_base.num);
    let rate = if field_sample {
        Rational::new(
            rate.num
                .checked_mul(2)
                .ok_or_else(|| "nested field-rate grid overflowed".to_owned())?,
            rate.den,
        )
    } else {
        rate
    };
    // Covering selects floor; reverse/hold use ceil-1. The resulting child
    // evaluation is a concrete grid coordinate, so its own downstream sources
    // start from that coordinate rather than consuming this boundary again.
    target.to_frame_position(rate).map_err(|error| error.to_string())
}

fn collect_nested_demands(
    plan: &TimelineRenderPlan,
    temporal_batches: &[TimelineTemporalDemandBatch],
) -> Vec<NestedDemand> {
    let mut demands = Vec::new();
    let temporal_placements = temporal_batches
        .iter()
        .map(TimelineTemporalDemandBatch::placement)
        .collect::<HashSet<_>>();
    for element in &plan.elements {
        match element {
            TimelineRenderPlanElement::NestedSequence(nested) => {
                if !temporal_placements.contains(&nested.placement) {
                    demands.push(NestedDemand {
                        placement: nested.placement,
                        sample: PreparedVisualNestedSample::Current,
                        sequence_id: nested.sequence_id,
                        source_sample: nested.source_sample,
                        color_processing: nested.color_processing,
                    });
                }
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                collect_transition_nested_demand(
                    &transition.left,
                    &temporal_placements,
                    &mut demands,
                );
                collect_transition_nested_demand(
                    &transition.right,
                    &temporal_placements,
                    &mut demands,
                );
            }
            TimelineRenderPlanElement::Media(_)
            | TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::BasicTitle(_)
            // Named producers resolve the selected endpoint/child only on demand.
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }
    for batch in temporal_batches {
        for demand in batch.source_demands() {
            if let TimelineTemporalSource::NestedSequence {
                sequence_id,
                source_sample,
                color_processing,
            } = &demand.source
            {
                demands.push(NestedDemand {
                    placement: demand.placement,
                    sample: PreparedVisualNestedSample::Temporal(demand.effect_request),
                    sequence_id: *sequence_id,
                    source_sample: *source_sample,
                    color_processing: *color_processing,
                });
            }
        }
    }
    demands
}

fn collect_transition_nested_demand(
    input: &TimelineTransitionInputPlan,
    temporal_placements: &HashSet<TimelineClipExecutionRef>,
    demands: &mut Vec<NestedDemand>,
) {
    if let TimelineTransitionInputPlan::NestedSequence(nested) = input {
        if temporal_placements.contains(&nested.placement) {
            return;
        }
        demands.push(NestedDemand {
            placement: nested.placement,
            sample: PreparedVisualNestedSample::Current,
            sequence_id: nested.sequence_id,
            source_sample: nested.source_sample,
            color_processing: nested.color_processing,
        });
    }
}

fn normalize_preview_resolution_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.125, 1.0)
    } else {
        0.5
    }
}

fn validate_resolution(
    sequence_id: SequenceId,
    resolution: Resolution,
) -> Result<(), PreparedVisualFrameClosureError> {
    if resolution.width == 0 || resolution.height == 0 {
        return Err(PreparedVisualFrameClosureError::InvalidResolution { sequence_id, resolution });
    }
    Ok(())
}

/// Fail-closed recursive visual-closure construction error.
#[derive(Debug)]
pub enum PreparedVisualFrameClosureError {
    /// Root requests are expressed only on a nonnegative Evaluation Grid.
    NegativeRootFrame {
        /// Rejected root frame.
        frame: i64,
    },
    /// Preview runtime divisor was zero.
    InvalidPreviewDimensionDivisor,
    /// Sequence execution raster was empty.
    InvalidResolution {
        /// Sequence whose raster is invalid.
        sequence_id: SequenceId,
        /// Rejected raster.
        resolution: Resolution,
    },
    /// The immutable request carried the same Sequence identity more than once.
    DuplicateSequenceIdentity {
        /// Ambiguous Sequence identity.
        sequence_id: SequenceId,
    },
    /// The consumer could not bind an immutable Program to a Sequence.
    ProgramResolution {
        /// Sequence requiring preparation.
        sequence_id: SequenceId,
        /// Consumer-owned preparation diagnostic.
        reason: String,
    },
    /// A resolved Program belonged to a different author identity or revision.
    ProgramIdentityMismatch {
        /// Requested Sequence identity.
        sequence_id: SequenceId,
        /// Requested Sequence revision.
        sequence_revision: SequenceRevision,
        /// Resolved Program identity.
        program_sequence_id: SequenceId,
        /// Resolved Program revision.
        program_sequence_revision: SequenceRevision,
    },
    /// The Sequence's conservative author projection could not be fingerprinted.
    ProgramAuthorFingerprint {
        /// Sequence whose projection failed.
        sequence_id: SequenceId,
        /// Canonical encoding diagnostic.
        reason: String,
    },
    /// A Program did not compile the exact supplied author projection.
    ProgramAuthorMismatch {
        /// Sequence whose author projection differed.
        sequence_id: SequenceId,
        /// Revision that was insufficient to prove equality.
        sequence_revision: SequenceRevision,
    },
    /// Nested depth exceeded the validated product limit.
    DepthExceeded {
        /// Sequence reached beyond the limit.
        sequence_id: SequenceId,
        /// Maximum allowed child depth.
        maximum: usize,
    },
    /// A Sequence repeated on the active instance path.
    Cycle {
        /// Closed cycle path, including the repeated final identity.
        path: Vec<SequenceId>,
    },
    /// A nested plan referred to a Sequence absent from the immutable closure.
    MissingNestedSequence {
        /// Sequence containing the bad reference.
        parent_sequence_id: SequenceId,
        /// Missing child identity.
        nested_sequence_id: SequenceId,
        /// Exact parent placement.
        placement: Box<TimelineClipExecutionRef>,
    },
    /// Nested source time could not project to the child grid.
    NestedTimeProjection {
        /// Parent Sequence.
        parent_sequence_id: SequenceId,
        /// Child Sequence.
        nested_sequence_id: SequenceId,
        /// Exact placement.
        placement: Box<TimelineClipExecutionRef>,
        /// Exact source time.
        source_time: TimelineTime,
        /// Arithmetic failure.
        reason: String,
    },
    /// Nested source demand projected before child-domain zero.
    InsufficientNestedHandle {
        /// Parent Sequence.
        parent_sequence_id: SequenceId,
        /// Child Sequence.
        nested_sequence_id: SequenceId,
        /// Exact placement.
        placement: Box<TimelineClipExecutionRef>,
        /// Rejected child-local source time.
        source_time: TimelineTime,
    },
    /// Internal recursion attempted to prepare a negative child frame.
    NegativeNestedFrame {
        /// Child Sequence.
        sequence_id: SequenceId,
        /// Rejected frame.
        frame: i64,
    },
    /// A frame could not convert to exact Sequence-local time.
    FrameTimeProjection {
        /// Sequence being prepared.
        sequence_id: SequenceId,
        /// Exact frame.
        frame: i64,
        /// Arithmetic failure.
        reason: String,
    },
    /// Consumer evaluation failed before source materialization.
    Evaluation {
        /// Sequence being evaluated.
        sequence_id: SequenceId,
        /// Exact frame.
        frame: i64,
        /// Consumer-owned diagnostic.
        reason: String,
    },
    /// Consumer returned a plan for another frame.
    EvaluationFrameMismatch {
        /// Sequence being evaluated.
        sequence_id: SequenceId,
        /// Requested frame.
        requested: i64,
        /// Frame carried by the returned plan.
        evaluated: i64,
    },
    /// Consumer returned a plan on another Evaluation Grid.
    EvaluationGridMismatch {
        /// Sequence being evaluated.
        sequence_id: SequenceId,
        /// Sequence grid.
        expected: mondrian_core::Rational,
        /// Plan grid.
        evaluated: mondrian_core::Rational,
    },
    /// Temporal Effect extent did not equal the nested child canvas.
    TemporalNestedExtentMismatch {
        /// Parent Sequence.
        parent_sequence_id: SequenceId,
        /// Child Sequence.
        nested_sequence_id: SequenceId,
        /// Exact placement.
        placement: Box<TimelineClipExecutionRef>,
        /// Canonical child canvas.
        child_resolution: Resolution,
        /// Effect-declared source extent.
        required_resolution: Resolution,
    },
    /// A child Sequence could not derive a valid context from its parent.
    ColorContext {
        /// Parent Sequence.
        parent_sequence_id: SequenceId,
        /// Child Sequence.
        nested_sequence_id: SequenceId,
        /// Closed-context validation diagnostic.
        reason: String,
    },
    /// A plan emitted the same exact nested binding twice.
    DuplicateNestedBinding {
        /// Parent Sequence.
        parent_sequence_id: SequenceId,
        /// Exact placement.
        placement: Box<TimelineClipExecutionRef>,
        /// Current or temporal sample identity, allocated only on failure.
        sample: Box<PreparedVisualNestedSample>,
    },
    /// Closure exceeded its typed node-index capacity.
    NodeCapacityExceeded,
    /// Conservative materialized-output byte arithmetic overflowed.
    CpuMaterializationEstimateOverflow,
    /// Internal node insertion invariant failed.
    InternalNodeMissing {
        /// Missing node.
        node: PreparedVisualFrameNodeId,
    },
}

impl fmt::Display for PreparedVisualFrameClosureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegativeRootFrame { frame } => {
                write!(formatter, "root visual frame {frame} is negative")
            }
            Self::InvalidPreviewDimensionDivisor => {
                write!(formatter, "Preview child-canvas divisor must be non-zero")
            }
            Self::InvalidResolution { sequence_id, resolution } => write!(
                formatter,
                "Sequence {sequence_id} visual canvas is invalid: {}x{}",
                resolution.width, resolution.height
            ),
            Self::DuplicateSequenceIdentity { sequence_id } => write!(
                formatter,
                "visual frame closure request contains duplicate Sequence identity {sequence_id}"
            ),
            Self::ProgramResolution { sequence_id, reason } => write!(
                formatter,
                "Sequence {sequence_id} visual Program resolution failed: {reason}"
            ),
            Self::ProgramIdentityMismatch {
                sequence_id,
                sequence_revision,
                program_sequence_id,
                program_sequence_revision,
            } => write!(
                formatter,
                "Sequence {sequence_id} revision {sequence_revision:?} resolved visual Program {program_sequence_id} revision {program_sequence_revision:?}"
            ),
            Self::ProgramAuthorFingerprint { sequence_id, reason } => write!(
                formatter,
                "Sequence {sequence_id} visual Program author validation failed: {reason}"
            ),
            Self::ProgramAuthorMismatch { sequence_id, sequence_revision } => write!(
                formatter,
                "Sequence {sequence_id} revision {sequence_revision:?} visual Program author fingerprint mismatched"
            ),
            Self::DepthExceeded { sequence_id, maximum } => write!(
                formatter,
                "nested Sequence depth exceeded {maximum} at {sequence_id}"
            ),
            Self::Cycle { path } => write!(
                formatter,
                "nested Sequence cycle detected: {}",
                path.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
            Self::MissingNestedSequence {
                parent_sequence_id,
                nested_sequence_id,
                placement,
            } => write!(
                formatter,
                "Sequence {parent_sequence_id} placement {} references missing nested Sequence {nested_sequence_id}",
                placement.clip_id
            ),
            Self::NestedTimeProjection {
                parent_sequence_id,
                nested_sequence_id,
                placement,
                source_time,
                reason,
            } => write!(
                formatter,
                "Sequence {parent_sequence_id} placement {} cannot project nested Sequence {nested_sequence_id} source time {source_time}: {reason}",
                placement.clip_id
            ),
            Self::InsufficientNestedHandle {
                parent_sequence_id,
                nested_sequence_id,
                placement,
                source_time,
            } => write!(
                formatter,
                "Sequence {parent_sequence_id} placement {} has insufficient source handle for nested Sequence {nested_sequence_id} at {source_time}",
                placement.clip_id
            ),
            Self::NegativeNestedFrame { sequence_id, frame } => write!(
                formatter,
                "nested Sequence {sequence_id} projected to negative frame {frame}"
            ),
            Self::FrameTimeProjection { sequence_id, frame, reason } => write!(
                formatter,
                "Sequence {sequence_id} frame {frame} cannot project to exact time: {reason}"
            ),
            Self::Evaluation { sequence_id, frame, reason } => write!(
                formatter,
                "Sequence {sequence_id} frame {frame} visual evaluation failed: {reason}"
            ),
            Self::EvaluationFrameMismatch { sequence_id, requested, evaluated } => write!(
                formatter,
                "Sequence {sequence_id} visual evaluation returned frame {evaluated} for request {requested}"
            ),
            Self::EvaluationGridMismatch { sequence_id, expected, evaluated } => write!(
                formatter,
                "Sequence {sequence_id} visual evaluation grid mismatch: expected {expected}, returned {evaluated}"
            ),
            Self::TemporalNestedExtentMismatch {
                parent_sequence_id,
                nested_sequence_id,
                placement,
                child_resolution,
                required_resolution,
            } => write!(
                formatter,
                "Sequence {parent_sequence_id} placement {} temporal nested Sequence {nested_sequence_id} canvas {}x{} differs from required {}x{}",
                placement.clip_id,
                child_resolution.width,
                child_resolution.height,
                required_resolution.width,
                required_resolution.height
            ),
            Self::ColorContext {
                parent_sequence_id,
                nested_sequence_id,
                reason,
            } => write!(
                formatter,
                "Sequence {parent_sequence_id} cannot derive nested Sequence {nested_sequence_id} color context: {reason}"
            ),
            Self::DuplicateNestedBinding { parent_sequence_id, placement, sample } => write!(
                formatter,
                "Sequence {parent_sequence_id} placement {} emitted duplicate nested binding {sample:?}",
                placement.clip_id
            ),
            Self::NodeCapacityExceeded => {
                write!(formatter, "visual frame closure exceeds u32 node capacity")
            }
            Self::CpuMaterializationEstimateOverflow => {
                write!(formatter, "visual frame closure CPU materialization estimate overflowed")
            }
            Self::InternalNodeMissing { node } => {
                write!(formatter, "visual frame closure lost node {}", node.index())
            }
        }
    }
}

impl std::error::Error for PreparedVisualFrameClosureError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        evaluate_prepared_visual_program, execute_prepared_visual_closure,
        PreparedVisualExecutionAdapter, PreparedVisualExecutionNodeInputs, PreparedVisualProgram,
        TimelineCompositeScratch, TimelineCpuCompositePrecision, TimelineCpuWorkingSetError,
        TimelineCpuWorkingSetGrant,
    };
    use mondrian_core::timeline_data::TimelineClipEndpointContext;
    use mondrian_core::{
        ExecutionCancellationToken, ProjectColorEnvironment, Rational, TimelineTimeRange,
    };
    use mondrian_effects::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition, EffectDeterminism,
        EffectExecutionContinuity, EffectExecutionContract, EffectExecutionModes,
        EffectFrameExtent, EffectGraphTopology, EffectNode, EffectRenderOp, EffectResourceLifetime,
        EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent, EffectTemporalSpan,
        EffectType,
    };
    use mondrian_timeline::{Clip, Track, VideoTransition};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn frame_time(frame: i64, time_base: Rational) -> TimelineTime {
        TimelineTime::from_frame_position(FramePosition::new(frame, time_base))
            .expect("exact frame time")
    }

    fn root_color_context(sequence: &Sequence) -> ProgramColorContext {
        sequence
            .settings
            .root_program_color_context(&ProjectColorEnvironment::default())
            .expect("valid test color context")
    }

    fn prepare_direct_closure(
        root: &Sequence,
        sequences: &[Sequence],
        root_frame: i64,
        root_resolution: Resolution,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
    ) -> Result<PreparedVisualFrameClosure<()>, PreparedVisualFrameClosureError> {
        prepare_direct_closure_with_color_environment(
            root,
            sequences,
            FramePosition::new(root_frame, root.time_base()),
            root_resolution,
            child_canvas_policy,
            &ProjectColorEnvironment::default(),
        )
    }

    fn prepare_direct_closure_with_color_environment(
        root: &Sequence,
        sequences: &[Sequence],
        root_position: FramePosition,
        root_resolution: Resolution,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
        color_environment: &ProjectColorEnvironment,
    ) -> Result<PreparedVisualFrameClosure<()>, PreparedVisualFrameClosureError> {
        let root_color_context = root
            .settings
            .root_program_color_context(color_environment)
            .expect("valid test color context");
        prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: root,
                sequences,
                root_position,
                root_resolution,
                root_color_context,
                child_canvas_policy,
            },
            |sequence| {
                PreparedVisualProgram::prepare(sequence)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            },
            |program, position, resolution, _, _| {
                let plan = evaluate_prepared_visual_program(
                    program,
                    crate::TimelineEvaluationRequest::export(position),
                )
                .map_err(|error| error.to_string())?;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(resolution.width, resolution.height);
                let prepared = crate::timeline_temporal::prepare_timeline_temporal_execution(
                    program,
                    &plan,
                    7,
                    mondrian_effects::EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    mondrian_core::ExecutionCancellationToken::new(),
                )
                .map_err(|error| error.to_string())?;
                Ok(PreparedVisualFrameEvaluation::new(prepared, ()))
            },
        )
    }

    #[test]
    fn frame_node_copies_materialization_contract_from_its_exact_program() {
        let mut sequence = Sequence::new("node materialization contract");
        sequence.settings.resolution = Resolution { width: 4096, height: 2160 };
        sequence.settings.preview.resolution_scale = 0.625;
        sequence.settings.title_safe_margin = 0.08125;
        let execution_resolution = Resolution { width: 1920, height: 1080 };

        let closure = prepare_direct_closure(
            &sequence,
            &[],
            0,
            execution_resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("prepare closure");
        let node = closure.node(closure.root()).expect("root node");

        assert_eq!(node.execution_resolution(), execution_resolution);
        assert_eq!(node.author_resolution(), sequence.settings.resolution);
        assert_eq!(
            node.materialization_contract(),
            node.program().materialization_contract()
        );
        assert_eq!(
            node.materialization_contract().authored_preview_resolution_scale().to_bits(),
            sequence.settings.preview.resolution_scale.to_bits()
        );
        assert_eq!(
            node.title_safe_margin().to_bits(),
            sequence.settings.title_safe_margin.to_bits()
        );
    }

    #[test]
    fn frame_closure_does_not_resample_preview_scale_from_raw_sequence() {
        let production = include_str!("prepared_visual_frame_closure.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production frame-closure source");

        assert!(!production.contains("settings.preview.resolution_scale"));
        assert!(production.contains("authored_preview_resolution_scale"));
    }

    fn temporal_effect(offset: TimelineTime) -> EffectNode {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let effect_type =
            EffectType::External(format!("test.prepared-visual-closure.temporal.{id}"));
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Prepared visual closure temporal test",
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
                topology: EffectGraphTopology::LinearChain,
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: TimelineTime::ZERO.checked_sub(offset).expect("past offset"),
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .expect("register temporal test Effect");
        EffectNode::new(effect_type)
    }

    fn prepare_temporal_closure(
        root: &Sequence,
        sequences: &[Sequence],
        root_frame: i64,
        root_resolution: Resolution,
        child_canvas_policy: PreparedVisualChildCanvasPolicy,
        misreport_child_domain: bool,
    ) -> Result<PreparedVisualFrameClosure<()>, PreparedVisualFrameClosureError> {
        prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: root,
                sequences,
                root_position: FramePosition::new(root_frame, root.time_base()),
                root_resolution,
                root_color_context: root_color_context(root),
                child_canvas_policy,
            },
            |sequence| {
                PreparedVisualProgram::prepare(sequence)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            },
            |program, position, resolution, _, _| {
                let plan = evaluate_prepared_visual_program(
                    program,
                    crate::TimelineEvaluationRequest::export(position),
                )
                .map_err(|error| error.to_string())?;
                let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                let prepared = crate::timeline_temporal::prepare_timeline_temporal_execution(
                    program,
                    &plan,
                    7,
                    EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    ExecutionCancellationToken::new(),
                )
                .map_err(|error| error.to_string())?;
                let prepared = if misreport_child_domain {
                    // A producer that claims the owner's image domain is not
                    // evidence about its child. The structural guard must still
                    // refuse this malformed already-bound frame before pixels.
                    let sampling = program
                        .materialization_contract()
                        .image_sampling(resolution)
                        .map_err(|error| error.to_string())?;
                    prepared
                        .bind_temporal_nested_image_domains(|_| Ok((extent, sampling)))
                        .map_err(|error| error.to_string())?
                } else {
                    prepared
                };
                Ok(PreparedVisualFrameEvaluation::new(prepared, ()))
            },
        )
    }

    #[test]
    fn late_input_context_requires_original_child_program_path_and_raster() {
        let mut child = Sequence::new("frozen child");
        child.settings.resolution = Resolution { width: 2, height: 1 };
        let mut parent = Sequence::new("original parent");
        parent.settings.resolution = Resolution { width: 4, height: 2 };
        parent.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(child.id, TimelineTime::ZERO, TimelineTime::ONE, None)
                    .unwrap(),
            )
            .unwrap();
        let policy = PreparedVisualChildCanvasPolicy::Authored;
        let original = prepare_direct_closure(
            &parent,
            std::slice::from_ref(&child),
            0,
            parent.settings.resolution,
            policy,
        )
        .unwrap();
        let root = original.node(original.root()).unwrap();
        let child_program = original.node(root.bindings()[0].child()).unwrap().program();
        let [TimelineRenderPlanElement::NestedSequence(nested)] =
            root.evaluation().plan().elements.as_slice()
        else {
            panic!("one original child placement");
        };
        let context = root.source_context();
        let late = prepare_nested_visual_frame_closure(
            &context,
            nested.placement,
            &nested.temporal_source(),
            PreparedVisualNestedSample::ProcessorInput,
            policy,
            |id| Ok((id == child.id).then(|| Arc::clone(child_program))),
            |program, position, resolution, _, _| {
                let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                crate::prepare_timeline_frame_execution_uncached(
                    program,
                    crate::TimelineFrameExecutionRequest::new(
                        crate::TimelineEvaluationRequest::export(position),
                        context.execution_request().generation(),
                        context.execution_request().continuity(),
                        extent,
                        extent.full_frame_roi(),
                        context.execution_request().cancellation().clone(),
                    ),
                )
                .map(|frame| PreparedVisualFrameEvaluation::new(frame, ()))
                .map_err(|error| error.to_string())
            },
        )
        .unwrap();
        let selected = late.node(late.root()).unwrap().source_context();
        let resolve = |id| Ok((id == child.id).then(|| Arc::clone(child_program)));
        context.validate_processor_input_descendant(&selected, policy, resolve).unwrap();
        assert!(context
            .validate_processor_input_descendant(&selected, policy, |_| Ok(None))
            .is_err());
        let replacement = Arc::new(PreparedVisualProgram::prepare(&child).unwrap());
        assert!(context
            .validate_processor_input_descendant(&selected, policy, |_| {
                Ok(Some(Arc::clone(&replacement)))
            })
            .is_err());
        let mut wrong_raster = selected.clone();
        wrong_raster.execution_resolution.width += 1;
        assert!(context
            .validate_processor_input_descendant(&wrong_raster, policy, resolve)
            .is_err());
        let mut no_runtime_edge = selected.clone();
        no_runtime_edge.instance_path = context.instance_path.clone();
        assert!(context
            .validate_processor_input_descendant(&no_runtime_edge, policy, resolve)
            .is_err());
    }

    #[test]
    fn duplicate_sequence_identities_fail_before_frame_evaluation() {
        let root = Sequence::new("root");
        let duplicate = root.clone();
        let mut resolutions = 0_usize;
        let mut evaluations = 0_usize;
        let error = prepare_visual_frame_closure::<()>(
            PreparedVisualFrameClosureRequest {
                root_sequence: &root,
                sequences: &[duplicate],
                root_position: FramePosition::new(0, root.time_base()),
                root_resolution: root.settings.resolution,
                root_color_context: root_color_context(&root),
                child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
            },
            |_| {
                resolutions = resolutions.saturating_add(1);
                Err("duplicate request must not resolve a Program".to_owned())
            },
            |_, _, _, _, _| {
                evaluations = evaluations.saturating_add(1);
                Err("duplicate request must not evaluate".to_owned())
            },
        )
        .expect_err("duplicate Sequence identity must fail closed");

        assert_eq!(resolutions, 0);
        assert_eq!(evaluations, 0);
        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::DuplicateSequenceIdentity { sequence_id }
                if sequence_id == root.id
        ));
    }

    #[test]
    fn stale_same_revision_program_is_rejected_before_frame_evaluation() {
        let mut root = Sequence::new("stale Program");
        let stale =
            Arc::new(PreparedVisualProgram::prepare(&root).expect("prepare original Program"));
        root.settings.title_safe_margin += 0.01;
        let evaluated = std::cell::Cell::new(false);

        let error = prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: &root,
                sequences: &[],
                root_position: FramePosition::new(0, root.time_base()),
                root_resolution: Resolution { width: 64, height: 36 },
                root_color_context: root_color_context(&root),
                child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
            },
            |_| Ok(Arc::clone(&stale)),
            |_, _, _, _, _| {
                evaluated.set(true);
                Err::<PreparedVisualFrameEvaluation<()>, _>(
                    "stale Program reached frame evaluation".to_owned(),
                )
            },
        )
        .expect_err("stale same-revision Program must fail closed");

        assert!(!evaluated.get());
        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::ProgramResolution {
                sequence_id,
                reason,
            } if sequence_id == root.id && reason.contains("fingerprint")
        ));
    }

    #[test]
    fn closure_rejects_an_evaluator_plan_on_a_parallel_grid() {
        let root = Sequence::new("parallel evaluator grid");
        let expected = root.time_base();
        let equivalent_but_not_identical = Rational::new(expected.num * 2, expected.den * 2);

        let error = prepare_visual_frame_closure(
            PreparedVisualFrameClosureRequest {
                root_sequence: &root,
                sequences: &[],
                root_position: FramePosition::new(3, root.time_base()),
                root_resolution: Resolution { width: 64, height: 36 },
                root_color_context: root_color_context(&root),
                child_canvas_policy: PreparedVisualChildCanvasPolicy::Authored,
            },
            |sequence| {
                PreparedVisualProgram::prepare(sequence)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            },
            |program, position, resolution, _, _| {
                let mut plan = evaluate_prepared_visual_program(
                    program,
                    crate::TimelineEvaluationRequest::export(position),
                )
                .map_err(|error| error.to_string())?;
                plan.position.time_base = equivalent_but_not_identical;
                let extent =
                    mondrian_effects::EffectFrameExtent::new(resolution.width, resolution.height);
                let prepared = crate::timeline_temporal::prepare_timeline_temporal_execution(
                    program,
                    &plan,
                    7,
                    mondrian_effects::EffectExecutionContinuity::Discontinuous,
                    extent,
                    extent.full_frame_roi(),
                    mondrian_core::ExecutionCancellationToken::new(),
                )
                .map_err(|error| error.to_string())?;
                Ok(PreparedVisualFrameEvaluation::new(prepared, ()))
            },
        )
        .expect_err("closure must reject an evaluator plan on another grid");

        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::EvaluationGridMismatch {
                sequence_id,
                expected: returned_expected,
                evaluated,
            } if sequence_id == root.id
                && returned_expected == expected
                && evaluated == equivalent_but_not_identical
        ));
    }

    #[test]
    fn root_role_may_alias_its_exact_snapshot_in_the_sequence_collection() {
        let root = Sequence::new("root");
        let closure = prepare_direct_closure(
            &root,
            std::slice::from_ref(&root),
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("the root role is allowed to alias its exact indexed snapshot");

        assert_eq!(closure.len(), 1);
        assert_eq!(
            closure.node(closure.root()).expect("root node").sequence_id(),
            root.id
        );
    }

    #[test]
    fn distinct_sibling_instances_keep_paths_and_execute_once_in_binding_order() {
        let mut child = Sequence::new("child");
        child.settings.resolution = Resolution { width: 2, height: 1 };

        let mut root = Sequence::new("root");
        root.settings.resolution = Resolution { width: 4, height: 2 };
        let duration = frame_time(24, root.time_base());
        let first = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            duration,
            Some("first".to_owned()),
        )
        .expect("first placement");
        let first_id = first.id;
        root.video_tracks[0].add_clip(first).expect("first track");
        let mut second_track = Track::new_video("V2");
        let second = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            duration,
            Some("second".to_owned()),
        )
        .expect("second placement");
        let second_id = second.id;
        second_track.add_clip(second).expect("second track");
        root.video_tracks.push(second_track);

        let closure = prepare_direct_closure(
            &root,
            std::slice::from_ref(&child),
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("prepared closure");
        let root_node = closure.node(closure.root()).expect("root node");
        assert_eq!(root_node.bindings().len(), 2);
        let first_child = root_node
            .bindings()
            .iter()
            .find(|binding| binding.placement().clip_id == first_id)
            .expect("first binding")
            .child();
        let second_child = root_node
            .bindings()
            .iter()
            .find(|binding| binding.placement().clip_id == second_id)
            .expect("second binding")
            .child();
        assert_ne!(first_child, second_child);
        for child_id in [first_child, second_child] {
            let node = closure.node(child_id).expect("child node");
            assert_eq!(node.sequence_id(), child.id);
            assert_eq!(node.frame(), 0);
            assert_eq!(node.instance_path().len(), 1);
        }
        assert_ne!(
            closure.node(first_child).expect("first child").instance_path(),
            closure.node(second_child).expect("second child").instance_path()
        );

        struct RecordingAdapter {
            order: Vec<PreparedVisualFrameNodeId>,
            first_sibling: PreparedVisualFrameNodeId,
            second_sibling: PreparedVisualFrameNodeId,
        }

        impl PreparedVisualExecutionAdapter<()> for RecordingAdapter {
            type Output = PreparedVisualFrameNodeId;
            type Error = std::convert::Infallible;

            fn materialize_node(
                &mut self,
                inputs: PreparedVisualExecutionNodeInputs<'_, (), Self::Output>,
            ) -> Result<Self::Output, Self::Error> {
                if inputs.node().id() == self.second_sibling {
                    assert!(
                        inputs.child_output(self.first_sibling).is_none(),
                        "an Adapter must not observe a completed sibling output"
                    );
                }
                for binding in inputs.node().bindings() {
                    assert_eq!(
                        inputs.child_output(binding.child()),
                        Some(&binding.child()),
                        "every direct child must finish before its parent Adapter call"
                    );
                }
                assert_eq!(inputs.is_root(), inputs.inbound_binding().is_none());
                self.order.push(inputs.node().id());
                Ok(inputs.node().id())
            }
        }

        let mut adapter = RecordingAdapter {
            order: Vec::new(),
            first_sibling: first_child,
            second_sibling: second_child,
        };
        let output = execute_prepared_visual_closure(&closure, &mut adapter)
            .expect("shared execution driver");
        assert_eq!(output, closure.root());
        assert_eq!(
            adapter.order,
            vec![first_child, second_child, closure.root()]
        );
    }

    #[test]
    fn payload_finalization_reads_only_frozen_child_bindings_and_rasters() {
        let mut child = Sequence::new("payload child");
        child.settings.resolution = Resolution { width: 640, height: 360 };
        child.settings.preview.resolution_scale = 0.5;
        let mut root = Sequence::new("payload root");
        let duration = frame_time(24, root.time_base());
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    duration,
                    Some("payload child".to_owned()),
                )
                .expect("nested placement"),
            )
            .expect("add nested placement");

        let closure = prepare_direct_closure(
            &root,
            std::slice::from_ref(&child),
            0,
            Resolution { width: 1920, height: 1080 },
            PreparedVisualChildCanvasPolicy::preview_scaled(2).expect("Preview policy"),
        )
        .expect("prepared closure");
        let mapped = closure
            .try_map_payload(|node, closure| {
                Ok::<_, ()>(
                    node.bindings()
                        .iter()
                        .map(|binding| {
                            closure
                                .node(binding.child())
                                .expect("frozen child binding")
                                .execution_resolution()
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .expect("map closure payloads");

        let root_payload = mapped.node(mapped.root()).expect("root node").evaluation().payload();
        assert_eq!(root_payload, &[Resolution { width: 160, height: 90 }]);
        assert!(mapped.nodes()[1].evaluation().payload().is_empty());
    }

    #[test]
    fn mixed_rate_time_and_preview_child_canvas_are_bound_once() {
        let mut child = Sequence::new("30 fps child");
        child.settings.frame_rate = Rational::new(30, 1);
        child.settings.resolution = Resolution { width: 1280, height: 720 };
        child.settings.preview.resolution_scale = 0.5;
        child.settings.color.working_color_space = WorkingColorSpace::LinearRec2020;

        let mut root = Sequence::new("24 fps root");
        root.settings.frame_rate = Rational::new(24, 1);
        root.settings.color.working_color_space = WorkingColorSpace::LinearRec709;
        let duration = frame_time(24, root.time_base());
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    duration,
                    Some("child".to_owned()),
                )
                .expect("nested placement"),
            )
            .expect("add nested placement");

        let closure = prepare_direct_closure_with_color_environment(
            &root,
            std::slice::from_ref(&child),
            FramePosition::new(12, root.time_base()),
            Resolution { width: 64, height: 36 },
            PreparedVisualChildCanvasPolicy::preview_scaled(4).expect("Preview policy"),
            &ProjectColorEnvironment::new(mondrian_core::ColorEngine::Aces {
                preset: mondrian_core::AcesConfigPreset::StudioV4Aces2Ocio25,
            }),
        )
        .expect("prepared closure");
        let binding = &closure.node(closure.root()).expect("root").bindings()[0];
        assert_eq!(
            binding.source_sample(),
            mondrian_core::SourceSampleTarget::covering(
                TimelineTime::new(1, 2).expect("half second"),
            )
        );
        let child_node = closure.node(binding.child()).expect("child");
        assert_eq!(child_node.frame(), 15);
        assert_eq!(
            child_node.time(),
            TimelineTime::new(1, 2).expect("half second")
        );
        assert_eq!(
            child_node.execution_resolution(),
            Resolution { width: 160, height: 90 }
        );
        assert_eq!(
            binding.parent_working_color_space(),
            WorkingColorSpace::LinearRec709
        );
        assert_eq!(
            binding.child_working_color_space(),
            WorkingColorSpace::LinearRec2020
        );
        assert_eq!(
            child_node.color_context().working_color_space(),
            WorkingColorSpace::LinearRec2020
        );
    }

    #[test]
    fn nested_sources_cover_non_aligned_child_frame_cells() {
        // Literal cell selections, independent of the production projection.
        // The second case lands on a child half-frame, but the parent requested
        // frame cadence; numeric coincidence must not choose a field grid.
        for (root_rate, child_rate, expected_frame) in [
            (Rational::new(4, 1), Rational::new(3, 1), 0),
            (Rational::new(6, 1), Rational::new(3, 1), 0),
            (Rational::new(3, 1), Rational::new(4, 1), 1),
            (Rational::new(30000, 1001), Rational::new(24000, 1001), 0),
        ] {
            let mut child = Sequence::new("child frame cells");
            child.settings.frame_rate = child_rate;
            child.settings.resolution = Resolution { width: 2, height: 1 };
            let mut root = Sequence::new("mixed frame cells");
            root.settings.frame_rate = root_rate;
            root.video_tracks[0]
                .add_clip(
                    Clip::new_nested_sequence(
                        child.id,
                        TimelineTime::ZERO,
                        TimelineTime::ONE,
                        None,
                    )
                    .expect("nested Clip"),
                )
                .expect("placement");
            let closure = prepare_direct_closure(
                &root,
                std::slice::from_ref(&child),
                1,
                child.settings.resolution,
                PreparedVisualChildCanvasPolicy::Authored,
            )
            .expect("covering cell need not equal the requested time");
            let parent = closure.node(closure.root()).expect("root");
            let binding = &parent.bindings()[0];
            assert_eq!(
                binding.source_sample(),
                SourceSampleTarget::covering(parent.time())
            );
            let selected = closure.node(binding.child()).expect("child");
            assert_eq!(
                selected.position(),
                FramePosition::new(expected_frame, child.time_base())
            );
            assert!(selected.time() <= binding.source_sample().time());
        }
    }

    #[test]
    fn nested_reverse_and_hold_consume_the_boundary_once() {
        use mondrian_timeline::ClipSourceTimeMap;
        let mut grandchild = Sequence::new("downstream covering grid");
        grandchild.settings.frame_rate = Rational::new(6, 1);
        grandchild.settings.resolution = Resolution { width: 2, height: 1 };
        let mut child = Sequence::new("reverse child");
        child.settings.frame_rate = Rational::new(3, 1);
        child.settings.resolution = grandchild.settings.resolution;
        child.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    grandchild.id,
                    TimelineTime::ZERO,
                    TimelineTime::ONE,
                    None,
                )
                .expect("grandchild Clip"),
            )
            .expect("grandchild placement");
        let target = SourceSampleTarget::strict_predecessor(TimelineTime::ONE);
        for source_map in [
            ClipSourceTimeMap::constant(
                TimelineTime::ONE,
                mondrian_core::TimeScale::new(-1, 1).expect("reverse"),
            ),
            ClipSourceTimeMap::hold(target),
        ] {
            let mut root = Sequence::new("reverse and captured hold");
            root.settings.frame_rate = Rational::new(4, 1);
            let mut clip =
                Clip::new_nested_sequence(child.id, TimelineTime::ZERO, TimelineTime::ONE, None)
                    .expect("nested Clip");
            clip.replace_source_time_map(source_map).expect("source mapping");
            root.video_tracks[0].add_clip(clip).expect("placement");
            let closure = prepare_direct_closure(
                &root,
                &[child.clone(), grandchild.clone()],
                0,
                child.settings.resolution,
                PreparedVisualChildCanvasPolicy::Authored,
            )
            .expect("strict predecessor on the child frame grid");
            let binding = &closure.node(closure.root()).expect("root").bindings()[0];
            assert_eq!(binding.source_sample(), target);
            let selected = closure.node(binding.child()).expect("child");
            assert_eq!(
                selected.position(),
                FramePosition::new(2, child.time_base())
            );
            let next = &selected.bindings()[0];
            assert_eq!(
                next.source_sample(),
                SourceSampleTarget::covering(TimelineTime::new(2, 3).expect("selected child time"))
            );
            assert_eq!(
                closure.node(next.child()).expect("grandchild").position(),
                FramePosition::new(4, grandchild.time_base())
            );
            assert_eq!(selected.instance_path().len(), 1);
            assert_eq!(
                closure.node(next.child()).expect("grandchild").instance_path().len(),
                2
            );
        }
    }

    #[test]
    fn nested_sources_retain_explicit_field_sampling_cadence() {
        let mut child = Sequence::new("field child");
        child.settings.frame_rate = Rational::new(3, 1);
        child.settings.resolution = Resolution { width: 2, height: 1 };
        let mut root = Sequence::new("field parent");
        root.settings.frame_rate = Rational::new(4, 1);
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(child.id, TimelineTime::ZERO, TimelineTime::ONE, None)
                    .expect("nested Clip"),
            )
            .expect("placement");
        for (root_field, child_field) in [(0, 0), (1, 0), (2, 1)] {
            let closure = prepare_direct_closure_with_color_environment(
                &root,
                std::slice::from_ref(&child),
                FramePosition::new(root_field, Rational::new(1, 8)),
                child.settings.resolution,
                PreparedVisualChildCanvasPolicy::Authored,
                &ProjectColorEnvironment::default(),
            )
            .expect("explicit field-grid covering cell");
            let binding = &closure.node(closure.root()).expect("root").bindings()[0];
            assert_eq!(
                closure.node(binding.child()).expect("child").position(),
                FramePosition::new(child_field, Rational::new(1, 6))
            );
        }
    }

    #[test]
    fn transition_endpoints_are_distinct_instance_path_edges() {
        let child = Sequence::new("transition child");
        let mut root = Sequence::new("transition root");
        root.settings.frame_rate = Rational::new(30, 1);
        root.video_tracks.clear();
        let mut track = Track::new_video("V1");
        let left = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("one second"),
            Some("left".to_owned()),
        )
        .expect("left");
        let left_id = left.id;
        let right = Clip::new_nested_sequence(
            child.id,
            TimelineTime::new(1, 1).expect("right start"),
            TimelineTime::new(1, 1).expect("one second"),
            Some("right".to_owned()),
        )
        .expect("right");
        let right_id = right.id;
        track.add_clip(left).expect("left Clip");
        track.add_clip(right).expect("right Clip");
        root.video_tracks.push(track);
        let transition = VideoTransition::cross_dissolve(
            left_id,
            right_id,
            TimelineTimeRange::new(
                TimelineTime::new(29, 30).expect("transition start"),
                TimelineTime::new(2, 30).expect("transition duration"),
            )
            .expect("transition range"),
        );
        let transition_id = transition.id;
        root.video_transitions.push(transition);

        let closure = prepare_direct_closure(
            &root,
            std::slice::from_ref(&child),
            30,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("prepared closure");
        let bindings = closure.node(closure.root()).expect("root").bindings();
        assert_eq!(bindings.len(), 2);
        assert!(bindings.iter().any(|binding| {
            binding.placement().endpoint
                == TimelineClipEndpointContext::TransitionLeft { transition_id }
        }));
        assert!(bindings.iter().any(|binding| {
            binding.placement().endpoint
                == TimelineClipEndpointContext::TransitionRight { transition_id }
        }));
        assert!(bindings.iter().all(|binding| {
            closure.node(binding.child()).is_some_and(|node| {
                node.instance_path()
                    == [PreparedVisualNestedInstanceStep {
                        placement: binding.placement(),
                        sample: PreparedVisualNestedSample::Current,
                    }]
            })
        }));
    }

    #[test]
    fn temporal_nested_requests_bind_exact_history_without_current_alias() {
        let mut child = Sequence::new("temporal child");
        child.settings.frame_rate = Rational::new(30, 1);
        child.settings.resolution = Resolution { width: 4, height: 2 };
        let mut root = Sequence::new("temporal root");
        root.settings.frame_rate = Rational::new(30, 1);
        root.settings.resolution = Resolution { width: 4, height: 2 };
        let mut nested = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
            Some("temporal child".to_owned()),
        )
        .expect("nested placement");
        nested.add_effect_node(temporal_effect(
            TimelineTime::new(1, 30).expect("one frame"),
        ));
        root.video_tracks[0].add_clip(nested).expect("nested Clip");

        let closure = prepare_temporal_closure(
            &root,
            std::slice::from_ref(&child),
            1,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
            false,
        )
        .expect("temporal closure");
        let root_node = closure.node(closure.root()).expect("root");
        assert_eq!(root_node.bindings().len(), 2);
        assert!(root_node
            .bindings()
            .iter()
            .all(|binding| matches!(binding.sample(), PreparedVisualNestedSample::Temporal(_))));
        let mut child_frames = root_node
            .bindings()
            .iter()
            .map(|binding| closure.node(binding.child()).expect("child").frame())
            .collect::<Vec<_>>();
        child_frames.sort_unstable();
        assert_eq!(child_frames, vec![0, 1]);
    }

    #[test]
    fn temporal_nested_canvas_mismatch_fails_before_pixel_materialization() {
        let mut child = Sequence::new("small temporal child");
        child.settings.resolution = Resolution { width: 2, height: 1 };
        let mut root = Sequence::new("large temporal root");
        root.settings.resolution = Resolution { width: 4, height: 2 };
        let mut nested = Clip::new_nested_sequence(
            child.id,
            TimelineTime::ZERO,
            TimelineTime::new(1, 1).expect("duration"),
            None,
        )
        .expect("nested placement");
        nested.add_effect_node(temporal_effect(frame_time(1, root.time_base())));
        root.video_tracks[0].add_clip(nested).expect("nested Clip");

        let error = prepare_temporal_closure(
            &root,
            std::slice::from_ref(&child),
            1,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
            true,
        )
        .expect_err("temporal source resampling is not an admitted hidden fallback");
        assert!(
            matches!(
                &error,
                PreparedVisualFrameClosureError::TemporalNestedExtentMismatch {
                    child_resolution: Resolution { width: 2, height: 1 },
                    required_resolution: Resolution { width: 4, height: 2 },
                    ..
                }
            ),
            "unexpected temporal mismatch error: {error:?}"
        );
    }

    #[test]
    fn cycles_fail_before_any_recursive_materialization() {
        let mut root = Sequence::new("cycle root");
        let mut child = Sequence::new("cycle child");
        let root_duration = frame_time(24, root.time_base());
        let child_duration = frame_time(24, child.time_base());
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(child.id, TimelineTime::ZERO, root_duration, None)
                    .expect("root to child"),
            )
            .expect("root placement");
        child.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(root.id, TimelineTime::ZERO, child_duration, None)
                    .expect("child to root"),
            )
            .expect("child placement");

        let error = prepare_direct_closure(
            &root,
            std::slice::from_ref(&child),
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect_err("cycle must fail");
        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::Cycle { .. }
        ));
    }

    #[test]
    fn depth_limit_is_enforced_by_the_canonical_active_path() {
        let mut chain = (0..=MAX_NESTED_SEQUENCE_RENDER_DEPTH + 1)
            .map(|index| Sequence::new(format!("depth {index}")))
            .collect::<Vec<_>>();
        for index in 0..chain.len() - 1 {
            let child_id = chain[index + 1].id;
            let duration = frame_time(24, chain[index].time_base());
            chain[index].video_tracks[0]
                .add_clip(
                    Clip::new_nested_sequence(child_id, TimelineTime::ZERO, duration, None)
                        .expect("nested depth placement"),
                )
                .expect("add nested depth placement");
        }
        let root = chain.remove(0);
        let error = prepare_direct_closure(
            &root,
            &chain,
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect_err("depth beyond the product limit must fail");
        assert!(matches!(
            error,
            PreparedVisualFrameClosureError::DepthExceeded {
                maximum: MAX_NESTED_SEQUENCE_RENDER_DEPTH,
                ..
            }
        ));
    }

    #[test]
    fn materialization_estimate_overflow_fails_closed() {
        let root = Sequence::new("overflow");
        let closure = prepare_direct_closure(
            &root,
            &[],
            0,
            Resolution { width: u32::MAX, height: u32::MAX },
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("semantic closure can represent the nonzero extent");
        assert!(matches!(
            closure.conservative_cpu_materialization_active_bytes(),
            Err(PreparedVisualFrameClosureError::CpuMaterializationEstimateOverflow)
        ));
    }

    #[test]
    fn deferred_root_cpu_materialization_charges_only_real_children() {
        let mut child = Sequence::new("CPU child");
        child.settings.resolution = Resolution { width: 2, height: 1 };
        let mut root = Sequence::new("GPU root");
        root.settings.resolution = Resolution { width: 3840, height: 2160 };
        let flat = prepare_direct_closure(
            &root,
            &[],
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("flat closure");
        assert_eq!(
            flat.conservative_cpu_nested_materialization_active_bytes()
                .expect("nested estimate"),
            0
        );
        let time_base = root.time_base();
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    frame_time(24, time_base),
                    None,
                )
                .expect("nested placement"),
            )
            .expect("add nested");
        let closure = prepare_direct_closure(
            &root,
            &[child],
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("nested closure");
        let required = closure
            .conservative_cpu_nested_materialization_active_bytes()
            .expect("CPU child estimate");
        assert_eq!(required, 160);
        assert_eq!(
            closure
                .conservative_cpu_materialization_active_bytes()
                .expect("full CPU estimate"),
            663_552_032
        );
        let mut scratch = TimelineCompositeScratch::default();
        scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
            max_active_bytes: required - 1,
            max_retained_scratch_bytes: 0,
        });
        assert!(scratch
            .admit_cpu_active_working_set(required, TimelineCpuCompositePrecision::Float32)
            .is_err());
    }

    #[test]
    fn conservative_nested_outputs_share_the_compositor_hard_grant() {
        let mut child = Sequence::new("small child");
        child.settings.resolution = Resolution { width: 2, height: 1 };
        let mut root = Sequence::new("small root");
        root.settings.resolution = Resolution { width: 4, height: 2 };
        let root_time_base = root.time_base();
        root.video_tracks[0]
            .add_clip(
                Clip::new_nested_sequence(
                    child.id,
                    TimelineTime::ZERO,
                    frame_time(24, root_time_base),
                    None,
                )
                .expect("nested placement"),
            )
            .expect("add nested");
        let closure = prepare_direct_closure(
            &root,
            std::slice::from_ref(&child),
            0,
            root.settings.resolution,
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .expect("prepared closure");
        // Node outputs: (4*2 + 2*1) * 16 = 160. Largest-node local
        // compositor reserve: 4 * (4*2*16) = 512.
        let required = closure
            .conservative_cpu_materialization_active_bytes()
            .expect("checked estimate");
        assert_eq!(required, 672);

        let mut scratch = TimelineCompositeScratch::default();
        scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
            max_active_bytes: required - 1,
            max_retained_scratch_bytes: u64::MAX,
        });
        assert!(matches!(
            scratch.admit_cpu_active_working_set(required, TimelineCpuCompositePrecision::Float32),
            Err(TimelineCpuWorkingSetError::ActiveGrantExceeded {
                required_bytes: 672,
                granted_bytes: 671,
                precision: TimelineCpuCompositePrecision::Float32,
            })
        ));
        scratch.reconfigure_cpu_working_set(TimelineCpuWorkingSetGrant {
            max_active_bytes: required,
            max_retained_scratch_bytes: u64::MAX,
        });
        scratch
            .admit_cpu_active_working_set(required, TimelineCpuCompositePrecision::Float32)
            .expect("exact hard grant");
    }
    #[test]
    fn original_frame_request_survives_payload_mapping() {
        let sequence = Sequence::new("payload mapping owner");
        let closure = prepare_direct_closure(
            &sequence,
            &[],
            3,
            Resolution { width: 12, height: 8 },
            PreparedVisualChildCanvasPolicy::Authored,
        )
        .unwrap();
        let request =
            closure.node(closure.root()).unwrap().evaluation().execution_request().clone();
        let mapped = closure
            .try_map_payload(|node, _| {
                Ok::<_, ()>(node.evaluation().execution_request().generation())
            })
            .unwrap();
        request.cancellation().cancel();
        let evaluated = mapped.node(mapped.root()).unwrap().evaluation();
        assert!(evaluated.execution_request().cancellation().is_canceled());
        assert_eq!(
            evaluated.execution_request().evaluation(),
            request.evaluation()
        );
        assert_eq!(
            evaluated.execution_request().frame_extent(),
            request.frame_extent()
        );
        assert_eq!(*evaluated.payload(), request.generation());
    }
}

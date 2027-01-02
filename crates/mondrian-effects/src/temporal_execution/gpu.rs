//! Device-side schedule for one frozen finite temporal value program.
//!
//! The scalar executor in the parent module evaluates every time-expanded value
//! on the CPU. This module freezes the same program into an ordered device
//! schedule: leaves name the exact source instants and auxiliary rasters a host
//! must deliver, and every remaining step is one already-admitted GPU pass over
//! values that live on the device. Nothing here touches pixels, and no step is
//! invented for a graph shape the device cannot run: an unsupported value fails
//! the whole lowering so callers keep the CPU executor instead of executing a
//! silently different graph.

use super::*;
use crate::gpu_pipeline::{CompiledEffectGpuPipeline, EffectGpuSpatialPass};
use crate::gpu_plan::CompiledEffectGpuPlan;
use crate::EffectColorDomain;
use mondrian_core::BlendMode;
use std::fmt;

/// One value in the device schedule, addressed exactly like the scalar program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemporalGpuValue {
    /// One exact source instant.
    Source(TimelineTime),
    /// One host auxiliary raster, resolved by its evaluation context and slot.
    Auxiliary {
        /// Exact author time of the context that reads this slot.
        context_time: TimelineTime,
        /// Graph-declared external slot.
        slot: u32,
    },
    /// CPU rasterized alpha, distinct from host picture slots.
    Mask {
        /// Index of the frozen graph context.
        context: usize,
        /// Node providing this exact mask.
        node_id: EffectGraphNodeId,
    },
    /// One graph value inside one time-expanded context.
    Graph {
        /// Index into the frozen context list.
        context: usize,
        /// Node that produced the value.
        node_id: EffectGraphNodeId,
    },
}

impl TemporalGpuValue {
    /// Whether this value is delivered by the host instead of computed here.
    pub const fn is_leaf(self) -> bool {
        !matches!(self, Self::Graph { .. })
    }
}

/// One frozen graph instant the device schedule reads.
///
/// Passes that need a frame seed (blend modes and noise passes do) must be
/// recorded with the seed of the context whose value they produce, which is not
/// necessarily the output context's seed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemporalGpuContext {
    time: TimelineTime,
    frame_seed: i64,
}

impl TemporalGpuContext {
    /// Timeline instant this context was compiled and demanded at.
    pub const fn time(self) -> TimelineTime {
        self.time
    }

    /// Frame seed every pass of this context must be recorded with.
    pub const fn frame_seed(self) -> i64 {
        self.frame_seed
    }
}

/// Exact host request for one leaf value.
#[derive(Debug, Clone, Copy)]
pub enum TemporalGpuLeafRequest {
    /// A raw source instant.
    Source(EffectTemporalFrameRequest),
    /// A host auxiliary raster for one evaluation context.
    Auxiliary(EffectTemporalAuxiliaryDemand),
    /// A native vector mask, rasterized one leaf at a time at upload.
    Mask {
        /// Index in this schedule's frozen mask list.
        index: usize,
        /// Single RGBA staging plane plus path geometry and row scratch.
        working_bytes: u64,
    },
}

/// One leaf the host must materialize before the device schedule runs.
#[derive(Debug, Clone, Copy)]
pub struct TemporalGpuLeaf {
    value: TemporalGpuValue,
    request: TemporalGpuLeafRequest,
}

impl TemporalGpuLeaf {
    /// Value this raster feeds.
    pub const fn value(self) -> TemporalGpuValue {
        self.value
    }

    /// Exact host request.
    pub const fn request(self) -> TemporalGpuLeafRequest {
        self.request
    }
}

/// One device pass over values that are already resident.
#[derive(Debug, Clone)]
pub enum TemporalGpuStepOperation {
    /// One admitted point-wise operation.
    Point {
        /// Input value.
        input: TemporalGpuValue,
        /// Admitted fused plan; it reads `input` and writes the step's value.
        plan: Arc<CompiledEffectGpuPlan>,
    },
    /// One admitted spatial pass over a single value.
    Spatial {
        /// Input value.
        input: TemporalGpuValue,
        /// Admitted single-stage pipeline in the schedule's working space.
        plan: Arc<CompiledEffectGpuPipeline>,
    },
    /// A spatial stage with ordered optional ports and frozen auxiliary leaves.
    MultiSource {
        /// Current value and the destination grid.
        input: TemporalGpuValue,
        /// Single-stage plan with slots in kernel order and actual sampling.
        plan: Arc<CompiledEffectGpuPipeline>,
        /// Bound leaf values, deduplicated by the graph slot.
        auxiliary: Arc<[(u32, TemporalGpuValue)]>,
    },
    /// Straight-alpha cross-fade between two exact values.
    TemporalBlend {
        /// Value at the first instant.
        input: TemporalGpuValue,
        /// Value at the second instant.
        sample: TemporalGpuValue,
        /// Weight of `sample`, matching `coverage::mix_straight_rgba`.
        mix: f32,
    },
    /// Preserve all Float32 channels of one exact stage input.
    TemporalHold {
        /// Value at the held instant.
        input: TemporalGpuValue,
    },
    /// Bidirectional flow and temporal reconstruction on resident frame textures.
    Motion {
        /// Chronological stage-entering values including the unique center.
        inputs: Arc<[TemporalGpuValue]>,
        /// Frozen operation and exact shifts.
        grade: crate::motion_window::MotionGrade,
    },
    /// Whole-frame histogram reduction over one exact frozen window.
    Histogram {
        /// All selected entering values in chronological order, including current.
        inputs: Arc<[TemporalGpuValue]>,
        /// Index of the unique zero-shift input in `inputs`.
        current: usize,
        /// Device kernel with controls evaluated at the output instant.
        pass: EffectGpuSpatialPass,
    },
    /// Correct against a frozen stage input at the owner's exact start.
    Deflicker {
        /// Current stage input.
        input: TemporalGpuValue,
        /// The same entering edge evaluated at the reference instant.
        reference: TemporalGpuValue,
        /// Both sets of authored anchors and the working-space luma weights.
        grade: crate::DeflickerGrade,
    },
    /// Motion-gated grain reduction using the same two samples as scalar execution.
    TemporalGrain {
        /// Value at the output instant.
        input: TemporalGpuValue,
        /// Previous and following values in author time, when available.
        neighbors: [Option<TemporalGpuValue>; 2],
        /// Frozen noise profile and motion controls.
        grade: crate::grain_temporal::GrainTemporalGrade,
    },
    /// Generate an AlphaMask from the exact working RGB value at this instant.
    Qualifier {
        /// Scene-linear input used to evaluate the selection.
        input: TemporalGpuValue,
        /// Frozen selection and feather controls.
        qualifier: Arc<crate::PreparedQualifier>,
    },
    /// Select an AlphaMask without applying the source coverage.
    KeyMatte {
        /// Straight scene-linear input.
        input: TemporalGpuValue,
        /// Frozen device selection.
        producer: crate::GpuMatteSelection,
    },
    /// Apply an AlphaMask to scene-linear coverage.
    Mask {
        /// Input retaining straight RGB.
        input: TemporalGpuValue,
        /// Independently materialized AlphaMask.
        mask: TemporalGpuValue,
        /// Apply the complement of the selection.
        invert: bool,
        /// Coverage combination rule.
        mask_op: crate::MaskOp,
    },
    /// Soften the final combined AlphaMask without leaving the alpha domain.
    MatteFeather {
        /// Mask value to soften.
        input: TemporalGpuValue,
        /// Shared fractional box controls.
        kernel: crate::box_blur::MatteFeatherKernel,
    },
    /// Display the graph's exact AlphaMask as opaque working RGB.
    MattePreview {
        /// Mask value to observe.
        input: TemporalGpuValue,
        /// Reverse the displayed coverage.
        invert: bool,
    },
    /// Combine two AlphaMask values without leaving the alpha domain.
    MaskCombine {
        /// Left matte.
        left: TemporalGpuValue,
        /// Right matte.
        right: TemporalGpuValue,
        /// Operation used by the scalar mask graph.
        mask_op: crate::MaskCombineMode,
    },
    /// Interpolate working RGB through a matte, retaining base alpha.
    MatteMix {
        /// Unprocessed working RGB and its coverage.
        base: TemporalGpuValue,
        /// Processed working RGB.
        graded: TemporalGpuValue,
        /// Per-pixel contribution of the processed value.
        matte: TemporalGpuValue,
        /// Scale applied to the matte.
        amount: f32,
    },
    /// Compare processed and entering working RGB without changing coverage.
    PreviewWindow {
        original: TemporalGpuValue,
        processed: TemporalGpuValue,
        window: crate::EffectPreviewWindow,
    },
    /// Annotate the native decoded raster selected for grain measurement.
    GrainSampleBoxes {
        input: TemporalGpuValue,
        boxes: Arc<crate::grain_calibration::GrainSampleBoxes>,
    },
    /// Composite one value over another with the graph's own blend policy.
    Blend {
        /// Base value.
        base: TemporalGpuValue,
        /// Overlay value.
        overlay: TemporalGpuValue,
        /// Overlay weight.
        opacity: f32,
        /// Blend policy.
        blend_mode: BlendMode,
    },
    /// An auxiliary pass that reads a second, graph-local value.
    Auxiliary {
        /// Primary value.
        input: TemporalGpuValue,
        /// Auxiliary value; it is a resident value, never a host slot.
        auxiliary: TemporalGpuValue,
        /// Admitted pass with no external slot.
        pass: EffectGpuSpatialPass,
    },
}

/// One scheduled device pass.
#[derive(Debug, Clone)]
pub struct TemporalGpuStep {
    value: TemporalGpuValue,
    operation: TemporalGpuStepOperation,
}

impl TemporalGpuStep {
    /// Value this pass writes.
    pub const fn value(&self) -> TemporalGpuValue {
        self.value
    }

    /// Operation this pass performs.
    pub const fn operation(&self) -> &TemporalGpuStepOperation {
        &self.operation
    }
}

/// Why one frozen temporal program cannot be lowered onto the device.
///
/// Every variant is a fail-closed refusal: the caller must keep the CPU
/// executor. There is no partial schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectTemporalGpuPlanBlocker {
    /// The frozen request covers a sub-frame ROI.
    PartialRoi,
    /// The graph uses a node shape this schedule does not place on the device.
    UnsupportedNode {
        /// Refusing node.
        node_id: EffectGraphNodeId,
        /// Node kind name.
        kind: &'static str,
    },
    /// The node's operation has no admitted GPU pass.
    UnsupportedOperation {
        /// Refusing node.
        node_id: EffectGraphNodeId,
        /// Operation name.
        op: &'static str,
    },
    /// A point plan for the node was refused by the shared GPU admission.
    NodeNotAdmitted {
        /// Refusing node.
        node_id: EffectGraphNodeId,
        /// Exact shared admission reason.
        reason: String,
    },
    /// A node input address does not resolve inside its context.
    MissingGraphNode {
        /// Node whose input could not be addressed.
        node_id: EffectGraphNodeId,
    },
    /// A temporal operation has no expanded sample edge.
    MissingSampleEdge {
        /// Refusing node.
        node_id: EffectGraphNodeId,
    },
    /// A demanded leaf has no exact host request.
    MissingLeafRequest {
        /// Value whose request is missing.
        value: TemporalGpuValue,
    },
    /// A source instant resolved to an extent the output cannot consume.
    ExtentMismatch {
        /// Value whose extent differs from the output.
        value: TemporalGpuValue,
    },
    /// The time-expanded context could not be read back.
    MissingContext,
}

impl fmt::Display for EffectTemporalGpuPlanBlocker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PartialRoi => {
                formatter.write_str("frozen temporal request covers a sub-frame ROI")
            }
            Self::UnsupportedNode { node_id, kind } => {
                write!(
                    formatter,
                    "temporal node {:?} has unsupported kind {kind}",
                    node_id
                )
            }
            Self::UnsupportedOperation { node_id, op } => {
                write!(
                    formatter,
                    "temporal node {:?} has no device pass for {op}",
                    node_id
                )
            }
            Self::NodeNotAdmitted { node_id, reason } => {
                write!(
                    formatter,
                    "temporal node {:?} was not admitted: {reason}",
                    node_id
                )
            }
            Self::MissingGraphNode { node_id } => {
                write!(
                    formatter,
                    "temporal node {:?} has an unresolvable input",
                    node_id
                )
            }
            Self::MissingSampleEdge { node_id } => {
                write!(
                    formatter,
                    "temporal node {:?} has no expanded sample edge",
                    node_id
                )
            }
            Self::MissingLeafRequest { value } => {
                write!(
                    formatter,
                    "temporal leaf {value:?} has no exact host request"
                )
            }
            Self::ExtentMismatch { value } => {
                write!(
                    formatter,
                    "temporal source {value:?} does not match the output extent"
                )
            }
            Self::MissingContext => formatter.write_str("time-expanded graph context is missing"),
        }
    }
}

impl std::error::Error for EffectTemporalGpuPlanBlocker {}

/// One frozen, fully admitted device schedule for a finite temporal program.
///
/// The schedule is ordered: every step reads only values produced before it, so
/// a backend may record the passes in array order and materialize the root once.
#[derive(Debug, Clone)]
pub struct PreparedEffectTemporalGpuExecution {
    contexts: Arc<[TemporalGpuContext]>,
    leaves: Arc<[TemporalGpuLeaf]>,
    masks: Arc<[(Arc<CompiledEffectGraph>, EffectGraphNodeId)]>,
    steps: Arc<[TemporalGpuStep]>,
    root: TemporalGpuValue,
    request: EffectTemporalExecutionRequest,
    fingerprint: [u8; 32],
    cache_identity: [u8; 32],
}

impl PreparedEffectTemporalGpuExecution {
    /// Materialize a single host mask with the scalar rasterizer. Do not retain
    /// the RGBA buffer across uploads or manufacture an auxiliary slot.
    pub fn rasterize_mask(
        &self,
        index: usize,
        cancel: &ExecutionCancellationToken,
    ) -> Result<Vec<[f32; 4]>, EffectTemporalExecutionError> {
        let invalid = || EffectTemporalExecutionError::InvalidGraphLiveness {
            reason: "unknown mask in temporal device schedule",
        };
        let (graph, id) = self.masks.get(index).ok_or_else(invalid)?;
        let EffectGraphNodeKind::MaskSource { ref shape, feather, expansion, opacity, invert } =
            graph.graph().node(*id).ok_or_else(invalid)?.kind
        else {
            return Err(invalid());
        };
        let extent = self.frame_extent();
        let mask_error = |source| EffectTemporalExecutionError::MaskRasterFailed { source };
        let raster =
            crate::PreparedMaskRaster::prepare(shape, extent, feather, expansion, opacity, cancel)
                .map_err(mask_error)?;
        let mut pixels =
            raster.rasterize_rgba_f32(extent.full_frame_roi(), cancel).map_err(mask_error)?;
        if invert {
            invert_alpha_mask_f32_in_place(&mut pixels);
        }
        Ok(pixels)
    }

    /// Frozen graph instants, indexed by [`TemporalGpuValue::Graph`] contexts.
    pub fn contexts(&self) -> &[TemporalGpuContext] {
        &self.contexts
    }

    /// Frame seed a step's producing context was frozen with.
    ///
    /// Returns `None` for a leaf value, which carries no frame seed of its own.
    pub fn frame_seed(&self, value: TemporalGpuValue) -> Option<i64> {
        match value {
            TemporalGpuValue::Graph { context, .. } => {
                self.contexts.get(context).map(|context| context.frame_seed())
            }
            TemporalGpuValue::Source(_)
            | TemporalGpuValue::Auxiliary { .. }
            | TemporalGpuValue::Mask { .. } => None,
        }
    }

    /// Exact host rasters this schedule needs, in demand order.
    pub fn leaves(&self) -> &[TemporalGpuLeaf] {
        &self.leaves
    }

    /// Ordered device passes.
    pub fn steps(&self) -> &[TemporalGpuStep] {
        &self.steps
    }

    /// Value the caller must read back.
    pub const fn root(&self) -> TemporalGpuValue {
        self.root
    }

    /// Exact scheduler request this schedule was frozen from.
    pub const fn request(&self) -> &EffectTemporalExecutionRequest {
        &self.request
    }

    /// Output extent every pass works in.
    pub const fn frame_extent(&self) -> EffectFrameExtent {
        self.request.frame_extent()
    }

    /// Output sampling.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.request.sampling()
    }

    /// Frozen program fingerprint this schedule was derived from.
    pub const fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Identity of a device-completed tile for this exact schedule.
    pub const fn cache_identity(&self) -> [u8; 32] {
        self.cache_identity
    }

    /// Number of device passes.
    pub fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// Whether the schedule needs no device pass beyond the host leaves.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

impl EffectTemporalExecutionOutput {
    /// Package one device-completed root tile under this schedule's identity.
    pub fn from_device_tile(
        tile: EffectFrameTileF32,
        cache_identity: [u8; 32],
        provider_requests: usize,
        peak_working_bytes: usize,
    ) -> Self {
        Self {
            tile,
            cache_identity: Some(cache_identity),
            provider_requests,
            execution_tiles: 1,
            peak_working_bytes,
        }
    }
}

impl PreparedEffectTemporalExecution {
    /// Freeze this program into an ordered device schedule.
    ///
    /// Returns a typed blocker instead of a partial schedule whenever the graph
    /// uses a shape the device cannot run exactly.
    pub fn plan_gpu_execution(
        &self,
    ) -> Result<PreparedEffectTemporalGpuExecution, EffectTemporalGpuPlanBlocker> {
        let request = self.request();
        let roi = request.output_roi();
        let frame = request.frame_extent();
        if roi.x() != 0
            || roi.y() != 0
            || roi.width() != frame.width()
            || roi.height() != frame.height()
        {
            return Err(EffectTemporalGpuPlanBlocker::PartialRoi);
        }
        let program = self.program.as_ref();
        let extent = request.frame_extent();
        let contexts: Arc<[TemporalGpuContext]> = program
            .contexts()
            .iter()
            .map(|context| TemporalGpuContext {
                time: context.time,
                frame_seed: context.frame_seed,
            })
            .collect();
        let mut leaves = Vec::new();
        let mut masks = Vec::new();
        let mut steps = Vec::new();
        for address in program.ordered_values() {
            let value = gpu_value(program, *address)?;
            match *address {
                TemporalValueAddress::Source(time) => {
                    let exact = self
                        .demands()
                        .requests()
                        .iter()
                        .copied()
                        .find(|request| request.time() == time)
                        .ok_or(EffectTemporalGpuPlanBlocker::MissingLeafRequest { value })?;
                    if exact.frame_extent() != extent {
                        return Err(EffectTemporalGpuPlanBlocker::ExtentMismatch { value });
                    }
                    leaves.push(TemporalGpuLeaf {
                        value,
                        request: TemporalGpuLeafRequest::Source(exact),
                    });
                }
                TemporalValueAddress::Auxiliary { context, slot } => {
                    let context_time = program
                        .context(context)
                        .map_err(|_| EffectTemporalGpuPlanBlocker::MissingContext)?
                        .time;
                    let exact = self
                        .auxiliary_demands()
                        .demands()
                        .iter()
                        .copied()
                        .find(|demand| {
                            demand.context_time() == context_time && demand.slot() == slot
                        })
                        .ok_or(EffectTemporalGpuPlanBlocker::MissingLeafRequest { value })?;
                    leaves.push(TemporalGpuLeaf {
                        value,
                        request: TemporalGpuLeafRequest::Auxiliary(exact),
                    });
                }
                TemporalValueAddress::Graph { context, node_id } => {
                    let frozen = program
                        .context(context)
                        .map_err(|_| EffectTemporalGpuPlanBlocker::MissingContext)?;
                    if let Some(EffectGraphNodeKind::MaskSource { shape, .. }) =
                        frozen.graph.graph().node(node_id).map(|n| &n.kind)
                    {
                        let geometry = crate::PreparedMaskRaster::working_bytes_for_shape(shape)
                            .map_err(|e| EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                node_id,
                                reason: e.to_string(),
                            })?;
                        let working_bytes = (u64::from(extent.width())
                            * u64::from(extent.height()))
                        .saturating_mul(16)
                        .saturating_add(geometry as u64);
                        leaves.push(TemporalGpuLeaf {
                            value,
                            request: TemporalGpuLeafRequest::Mask {
                                index: masks.len(),
                                working_bytes,
                            },
                        });
                        masks.push((frozen.graph.clone(), node_id));
                        continue;
                    }
                    let modes = frozen
                        .graph
                        .node_execution_modes(node_id)
                        .ok_or(EffectTemporalGpuPlanBlocker::MissingGraphNode { node_id })?;
                    if !modes.contains(
                        EffectProcessingBackend::Gpu,
                        EffectWorkingPrecision::Float32,
                    ) {
                        return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                            node_id,
                            reason: "node does not admit GPU Float32 execution".to_owned(),
                        });
                    }
                    let node = frozen
                        .graph
                        .graph()
                        .node(node_id)
                        .ok_or(EffectTemporalGpuPlanBlocker::MissingGraphNode { node_id })?;
                    let operation = match &node.kind {
                        EffectGraphNodeKind::DomainEffect {
                            input,
                            op: crate::EffectRenderOp::MattePreview { invert },
                            domain_contract,
                        } if domain_contract.input == EffectColorDomain::AlphaMask
                            && domain_contract.output == EffectColorDomain::SceneLinearRgb =>
                        {
                            TemporalGpuStepOperation::MattePreview {
                                input: gpu_value(program, node_input(program, context, *input)?)?,
                                invert: *invert,
                            }
                        }
                        EffectGraphNodeKind::DomainEffect {
                            input,
                            op: crate::EffectRenderOp::Qualifier { qualifier },
                            domain_contract,
                        } if domain_contract.input == EffectColorDomain::SceneLinearRgb
                            && domain_contract.output == EffectColorDomain::AlphaMask =>
                        {
                            TemporalGpuStepOperation::Qualifier {
                                input: gpu_value(program, node_input(program, context, *input)?)?,
                                qualifier: Arc::clone(qualifier),
                            }
                        }
                        EffectGraphNodeKind::UnaryEffect {
                            op: crate::EffectRenderOp::TemporalFrameResample { weight, .. },
                            ..
                        }
                        | EffectGraphNodeKind::DomainEffect {
                            op: crate::EffectRenderOp::TemporalFrameResample { weight, .. },
                            ..
                        } => {
                            let Some(super::program::TemporalReads::Resample { first, following }) =
                                program.temporal_reads(*address)
                            else {
                                return Err(EffectTemporalGpuPlanBlocker::MissingSampleEdge {
                                    node_id,
                                });
                            };
                            let input = gpu_value(program, first)?;
                            if let Some(following) = following {
                                TemporalGpuStepOperation::TemporalBlend {
                                    input,
                                    sample: gpu_value(program, following)?,
                                    mix: *weight,
                                }
                            } else {
                                TemporalGpuStepOperation::TemporalHold { input }
                            }
                        }
                        kind if let Some(grade) = kind.motion_grade() => {
                            if matches!(&node.kind,EffectGraphNodeKind::DomainEffect{domain_contract,..}
                                    if *domain_contract!=crate::EffectColorDomainContract::SCENE_LINEAR)
                            {
                                return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                    node_id,
                                    reason: "motion filtering requires working RGB".into(),
                                });
                            }
                            let missing =
                                || EffectTemporalGpuPlanBlocker::MissingSampleEdge { node_id };
                            let values = program
                                .temporal_reads(*address)
                                .and_then(|reads| reads.motion_frames(grade.filter().input_count()))
                                .ok_or_else(missing)?
                                .iter()
                                .copied()
                                .map(|edge| gpu_value(program, edge))
                                .collect::<Result<Vec<_>, _>>()?;
                            TemporalGpuStepOperation::Motion { inputs: values.into(), grade }
                        }
                        EffectGraphNodeKind::UnaryEffect { input: graph_input, op }
                        | EffectGraphNodeKind::DomainEffect { input: graph_input, op, .. } => {
                            let entering = node_input(program, context, *graph_input)?;
                            let input = gpu_value(program, entering)?;
                            if let EffectGraphNodeKind::DomainEffect { domain_contract, .. } =
                                &node.kind
                                && let Some(kernel) =
                                    crate::box_blur::MatteFeatherKernel::for_graph_op(
                                        op,
                                        *domain_contract,
                                    )
                            {
                                TemporalGpuStepOperation::MatteFeather { input, kernel }
                            } else if let EffectGraphNodeKind::DomainEffect {
                                domain_contract, ..
                            } = &node.kind
                                && let Some(producer) =
                                    crate::GpuMatteSelection::for_graph_op(op, *domain_contract)
                            {
                                TemporalGpuStepOperation::KeyMatte { input, producer }
                            } else if let crate::EffectRenderOp::TemporalFrameBlend {
                                mix, ..
                            } = op
                            {
                                let sample = program.temporal_sample(*address).ok_or(
                                    EffectTemporalGpuPlanBlocker::MissingSampleEdge { node_id },
                                )?;
                                TemporalGpuStepOperation::TemporalBlend {
                                    input,
                                    sample: gpu_value(program, sample)?,
                                    mix: *mix,
                                }
                            } else if let crate::EffectRenderOp::SimpleWireRemoval {
                                grade,
                                frame_shift: Some(shift),
                            } = op
                            {
                                let Some(super::program::TemporalReads::FrameOffsetSample(sample)) =
                                    program.temporal_reads(*address)
                                else {
                                    return Err(EffectTemporalGpuPlanBlocker::MissingSampleEdge {
                                        node_id,
                                    });
                                };
                                if shift.is_zero() {
                                    TemporalGpuStepOperation::TemporalHold { input }
                                } else {
                                    // Use the stage-entering value in the sampled context. Its
                                    // upstream effects may differ from those at the output time.
                                    TemporalGpuStepOperation::Auxiliary {
                                        input,
                                        auxiliary: gpu_value(program, sample)?,
                                        pass: crate::EffectGpuSpatialPass::SimpleWireRemoval {
                                            grade: *grade,
                                        },
                                    }
                                }
                            } else if let Some((pass, plan)) = histogram_grade(op) {
                                if matches!(&node.kind,EffectGraphNodeKind::DomainEffect{domain_contract,..}
                                    if *domain_contract!=crate::EffectColorDomainContract::SCENE_LINEAR)
                                {
                                    return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                        node_id,
                                        reason: "histogram requires working RGB on both edges"
                                            .into(),
                                    });
                                }
                                let missing =
                                    || EffectTemporalGpuPlanBlocker::MissingSampleEdge { node_id };
                                let Some(super::program::TemporalReads::Window { samples, len }) =
                                    program.temporal_reads(*address)
                                else {
                                    return Err(missing());
                                };
                                plan.validate().map_err(|_| missing())?;
                                if len != plan.len() {
                                    return Err(missing());
                                }
                                let current = plan.current_index().ok_or_else(missing)?;
                                let inputs = samples[..usize::from(len)]
                                    .iter()
                                    .enumerate()
                                    .map(|(i, sample)| match (i == current, *sample) {
                                        (true, None) => Ok(input),
                                        (false, Some(edge)) => gpu_value(program, edge),
                                        _ => Err(missing()),
                                    })
                                    .collect::<Result<Vec<_>, _>>()?;
                                TemporalGpuStepOperation::Histogram {
                                    inputs: inputs.into(),
                                    current,
                                    pass,
                                }
                            } else if let crate::EffectRenderOp::Deflicker { grade } = op {
                                if let EffectGraphNodeKind::DomainEffect { domain_contract, .. } =
                                    &node.kind
                                    && (domain_contract.input != EffectColorDomain::SceneLinearRgb
                                        || domain_contract.output
                                            != EffectColorDomain::SceneLinearRgb)
                                {
                                    return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                        node_id,
                                        reason: "deflicker requires working RGB on both edges"
                                            .into(),
                                    });
                                }
                                match program.temporal_reads(*address) {
                                    Some(super::program::TemporalReads::Reference(None))
                                        if grade.reference_offset().is_zero() =>
                                    {
                                        TemporalGpuStepOperation::TemporalHold { input }
                                    }
                                    Some(super::program::TemporalReads::Reference(Some(
                                        reference,
                                    ))) if grade.reference_offset().is_negative() => {
                                        TemporalGpuStepOperation::Deflicker {
                                            input,
                                            reference: gpu_value(program, reference)?,
                                            grade: *grade,
                                        }
                                    }
                                    _ => {
                                        return Err(
                                            EffectTemporalGpuPlanBlocker::MissingSampleEdge {
                                                node_id,
                                            },
                                        )
                                    }
                                }
                            } else if let crate::EffectRenderOp::TemporalGrain { grade } = op {
                                let Some(super::program::TemporalReads::Neighbors(samples)) =
                                    program.temporal_reads(*address)
                                else {
                                    return Err(EffectTemporalGpuPlanBlocker::MissingSampleEdge {
                                        node_id,
                                    });
                                };
                                let [previous, following] = samples;
                                TemporalGpuStepOperation::TemporalGrain {
                                    input,
                                    neighbors: [
                                        previous
                                            .map(|sample| gpu_value(program, sample))
                                            .transpose()?,
                                        following
                                            .map(|sample| gpu_value(program, sample))
                                            .transpose()?,
                                    ],
                                    grade: *grade,
                                }
                            } else if let Some(pass) = crate::gpu_pipeline::spatial_pass_for(op) {
                                if !pass.raster_change().is_identity()
                                    || pass.auxiliary_slot().is_some()
                                    || matches!(&node.kind, EffectGraphNodeKind::DomainEffect {
                                        domain_contract, ..
                                    } if domain_contract.input != EffectColorDomain::SceneLinearRgb
                                        || domain_contract.output != EffectColorDomain::SceneLinearRgb)
                                {
                                    return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                        node_id,
                                        reason: format!(
                                            "{} requires a different raster, color domain, or auxiliary binding",
                                            pass.name(),
                                        ),
                                    });
                                }
                                let plan = CompiledEffectGpuPipeline::temporal_spatial_stage(
                                    &frozen.graph,
                                    *graph_input,
                                    node_id,
                                    pass,
                                );
                                if plan.requires_scene_projection() {
                                    return Err(EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                        node_id,
                                        reason: "spatial pass requires scene projection".to_owned(),
                                    });
                                }
                                let plan = if plan.requires_image_sampling() {
                                    plan.with_image_sampling(request.sampling())
                                } else {
                                    plan
                                };
                                TemporalGpuStepOperation::Spatial { input, plan: Arc::new(plan) }
                            } else {
                                let plan =
                                    crate::gpu_plan::lower_effect_graph_node_to_gpu_point_plan(
                                        &frozen.graph,
                                        node_id,
                                    )
                                    .map_err(|blocker| {
                                        EffectTemporalGpuPlanBlocker::NodeNotAdmitted {
                                            node_id,
                                            reason: blocker.to_string(),
                                        }
                                    })?;
                                TemporalGpuStepOperation::Point { input, plan: Arc::new(plan) }
                            }
                        }
                        EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
                            TemporalGpuStepOperation::Blend {
                                base: gpu_value(program, node_input(program, context, *base)?)?,
                                overlay: gpu_value(
                                    program,
                                    node_input(program, context, *overlay)?,
                                )?,
                                opacity: *opacity,
                                blend_mode: *blend_mode,
                            }
                        }
                        EffectGraphNodeKind::Mask { input, mask, invert, mask_op } => {
                            TemporalGpuStepOperation::Mask {
                                input: gpu_value(program, node_input(program, context, *input)?)?,
                                mask: gpu_value(program, node_input(program, context, *mask)?)?,
                                invert: *invert,
                                mask_op: *mask_op,
                            }
                        }
                        EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
                            TemporalGpuStepOperation::MaskCombine {
                                left: gpu_value(program, node_input(program, context, *left)?)?,
                                right: gpu_value(program, node_input(program, context, *right)?)?,
                                mask_op: *mask_op,
                            }
                        }
                        EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
                            TemporalGpuStepOperation::MatteMix {
                                base: gpu_value(program, node_input(program, context, *base)?)?,
                                graded: gpu_value(program, node_input(program, context, *graded)?)?,
                                matte: gpu_value(program, node_input(program, context, *matte)?)?,
                                amount: *amount,
                            }
                        }
                        EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
                            TemporalGpuStepOperation::PreviewWindow {
                                original: gpu_value(
                                    program,
                                    node_input(program, context, *original)?,
                                )?,
                                processed: gpu_value(
                                    program,
                                    node_input(program, context, *processed)?,
                                )?,
                                window: *window,
                            }
                        }
                        EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
                            let boxes = placement.boxes().ok_or(
                                EffectTemporalGpuPlanBlocker::UnsupportedNode {
                                    node_id: node.id,
                                    kind: "unbound grain sample display",
                                },
                            )?;
                            let input = gpu_value(program, node_input(program, context, *input)?)?;
                            if boxes.extent() != self.request.frame_extent() {
                                return Err(EffectTemporalGpuPlanBlocker::ExtentMismatch {
                                    value: input,
                                });
                            }
                            TemporalGpuStepOperation::GrainSampleBoxes {
                                input,
                                boxes: Arc::clone(boxes),
                            }
                        }
                        EffectGraphNodeKind::AuxiliaryEffect {
                            input,
                            auxiliary,
                            op,
                            role,
                            sampling,
                            output_matte,
                        } => {
                            let mut pass = crate::gpu_pipeline::lower_auxiliary_spatial_pass(
                                op,
                                *role,
                                *sampling,
                                None,
                                *output_matte,
                            )
                            .ok_or(
                                EffectTemporalGpuPlanBlocker::UnsupportedOperation {
                                    node_id,
                                    op: crate::gpu_plan::operation_name(op),
                                },
                            )?;
                            if let EffectGpuSpatialPass::VectorBlur { sampling, .. }
                            | EffectGpuSpatialPass::CameraLensBlur { sampling, .. }
                            | EffectGpuSpatialPass::LightingEffects { sampling, .. } = &mut pass
                            {
                                *sampling = Some(request.sampling());
                            }
                            TemporalGpuStepOperation::Auxiliary {
                                input: gpu_value(program, node_input(program, context, *input)?)?,
                                auxiliary: gpu_value(
                                    program,
                                    node_input(program, context, *auxiliary)?,
                                )?,
                                pass,
                            }
                        }
                        EffectGraphNodeKind::MultiSource { input, sources, effect } => {
                            let mut bindings = Vec::new();
                            let pass = effect.gpu_pass(
                                sources,
                                |source| {
                                    let leaf =
                                        gpu_value(program, node_input(program, context, source)?)?;
                                    let TemporalGpuValue::Auxiliary { slot, .. } = leaf else {
                                        return Err(
                                            EffectTemporalGpuPlanBlocker::UnsupportedNode {
                                                node_id,
                                                kind: "multi-source input is not an auxiliary leaf",
                                            },
                                        );
                                    };
                                    if !bindings.iter().any(|(bound_slot, _)| *bound_slot == slot) {
                                        bindings.push((slot, leaf));
                                    }
                                    Ok(slot)
                                },
                                || EffectTemporalGpuPlanBlocker::UnsupportedNode {
                                    node_id,
                                    kind: "missing motion window",
                                },
                            )?;
                            let plan = CompiledEffectGpuPipeline::temporal_spatial_stage(
                                &frozen.graph,
                                *input,
                                node_id,
                                pass,
                            )
                            .with_image_sampling(request.sampling());
                            TemporalGpuStepOperation::MultiSource {
                                input: gpu_value(program, node_input(program, context, *input)?)?,
                                plan: Arc::new(plan),
                                auxiliary: bindings.into(),
                            }
                        }
                        kind => {
                            return Err(EffectTemporalGpuPlanBlocker::UnsupportedNode {
                                node_id,
                                kind: crate::gpu_plan::node_kind_name(kind),
                            });
                        }
                    };
                    steps.push(TemporalGpuStep { value, operation });
                }
            }
        }
        let root = gpu_value(program, program.root())?;
        Ok(PreparedEffectTemporalGpuExecution {
            contexts,
            leaves: leaves.into(),
            masks: masks.into(),
            steps: steps.into(),
            root,
            request: request.clone(),
            fingerprint: program.fingerprint(),
            cache_identity: device_cache_identity(program.fingerprint(), request),
        })
    }
}

fn histogram_grade(
    op: &crate::EffectRenderOp,
) -> Option<(EffectGpuSpatialPass, crate::AutoCorrectTemporalPlan)> {
    match op {
        crate::EffectRenderOp::AutoCorrectTemporal { grade, plan } => {
            Some((EffectGpuSpatialPass::AutoCorrect { grade: *grade }, *plan))
        }
        crate::EffectRenderOp::ShadowHighlightTemporal { grade, plan } => Some((
            EffectGpuSpatialPass::ShadowHighlight { grade: *grade },
            *plan,
        )),
        _ => None,
    }
}

fn gpu_value(
    program: &PreparedTemporalValueProgram,
    address: TemporalValueAddress,
) -> Result<TemporalGpuValue, EffectTemporalGpuPlanBlocker> {
    Ok(match address {
        TemporalValueAddress::Source(time) => TemporalGpuValue::Source(time),
        TemporalValueAddress::Auxiliary { context, slot } => TemporalGpuValue::Auxiliary {
            context_time: program
                .context(context)
                .map_err(|_| EffectTemporalGpuPlanBlocker::MissingContext)?
                .time,
            slot,
        },
        TemporalValueAddress::Graph { context, node_id } => {
            let graph = &program
                .context(context)
                .map_err(|_| EffectTemporalGpuPlanBlocker::MissingContext)?
                .graph;
            if matches!(
                graph.graph().node(node_id).map(|n| &n.kind),
                Some(EffectGraphNodeKind::MaskSource { .. })
            ) {
                TemporalGpuValue::Mask { context, node_id }
            } else {
                TemporalGpuValue::Graph { context, node_id }
            }
        }
    })
}

/// Resolve one node input inside its own time-expanded context.
fn node_input(
    program: &PreparedTemporalValueProgram,
    context: usize,
    node_id: EffectGraphNodeId,
) -> Result<TemporalValueAddress, EffectTemporalGpuPlanBlocker> {
    program
        .address_for_input(context, node_id)
        .map_err(|_| EffectTemporalGpuPlanBlocker::MissingGraphNode { node_id })
}

/// Stable identity of a device-completed temporal tile.
fn device_cache_identity(
    fingerprint: [u8; 32],
    request: &EffectTemporalExecutionRequest,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"mondrian.effect-temporal-device-output.v1");
    digest.update(fingerprint);
    digest.update(request.generation().to_le_bytes());
    digest.update(request.output_time().numerator().to_le_bytes());
    digest.update(request.output_time().denominator().to_le_bytes());
    digest.update(request.output_frame_seed().to_le_bytes());
    let finalized = digest.finalize();
    let mut identity = [0u8; 32];
    identity.copy_from_slice(&finalized);
    identity
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectType;
    use mondrian_core::{AssetId, PropertyValue, VisualSourceReference, WorkingColorSpace};

    fn authored_echo() -> mondrian_core::effect_data::EffectNode {
        let mut echo = crate::instantiate_effect_node(EffectType::Echo).unwrap();
        for (key, value) in [
            ("echo_time", PropertyValue::Float(-0.25)),
            ("operator", PropertyValue::Enum("normal".to_owned())),
            ("starting_intensity", PropertyValue::Float(0.5)),
        ] {
            echo.set_static_value_by_parameter(&EffectType::Echo.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        echo
    }

    /// Echo over an optional Set Matte, exactly as production compiles it.
    fn echo_program(with_matte: bool) -> PreparedEffectProgram {
        let mut effects = Vec::new();
        if with_matte {
            let mut matte = crate::instantiate_effect_node(EffectType::SetMatte).unwrap();
            matte
                .set_static_value_by_parameter(
                    &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                    PropertyValue::VisualSource(VisualSourceReference::Asset {
                        asset_id: AssetId::new(),
                        retime: Default::default(),
                    }),
                )
                .unwrap();
            effects.push(matte);
        }
        effects.push(authored_echo());
        PreparedEffectProgram::prepare(&effects, &[], WorkingColorSpace::LinearRec709).unwrap()
    }

    fn extent() -> EffectFrameExtent {
        EffectFrameExtent::new(3, 2)
    }

    fn frozen(
        program: &PreparedEffectProgram,
        now: TimelineTime,
        roi: EffectPixelRoi,
    ) -> PreparedEffectTemporalExecution {
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            now,
            extent(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            roi,
            ExecutionCancellationToken::new(),
        );
        prepare_temporal_frame_execution(program, &request, |_| Ok(1)).unwrap()
    }

    fn step_inputs(operation: &TemporalGpuStepOperation) -> Vec<TemporalGpuValue> {
        match operation {
            TemporalGpuStepOperation::Point { input, .. }
            | TemporalGpuStepOperation::Spatial { input, .. }
            | TemporalGpuStepOperation::TemporalHold { input }
            | TemporalGpuStepOperation::Qualifier { input, .. }
            | TemporalGpuStepOperation::KeyMatte { input, .. }
            | TemporalGpuStepOperation::GrainSampleBoxes { input, .. }
            | TemporalGpuStepOperation::MatteFeather { input, .. }
            | TemporalGpuStepOperation::MattePreview { input, .. } => vec![*input],
            TemporalGpuStepOperation::Motion { inputs, .. }
            | TemporalGpuStepOperation::Histogram { inputs, .. } => inputs.to_vec(),
            TemporalGpuStepOperation::Deflicker { input, reference, .. } => {
                vec![*input, *reference]
            }
            TemporalGpuStepOperation::TemporalBlend { input, sample, .. } => {
                vec![*input, *sample]
            }
            TemporalGpuStepOperation::MultiSource { input, auxiliary, .. } => {
                std::iter::once(*input)
                    .chain(auxiliary.iter().map(|(_, value)| *value))
                    .collect()
            }
            TemporalGpuStepOperation::TemporalGrain { input, neighbors, .. } => {
                std::iter::once(*input).chain(neighbors.iter().flatten().copied()).collect()
            }
            TemporalGpuStepOperation::Blend { base, overlay, .. } => vec![*base, *overlay],
            TemporalGpuStepOperation::Mask { input, mask, .. } => vec![*input, *mask],
            TemporalGpuStepOperation::MaskCombine { left, right, .. } => vec![*left, *right],
            TemporalGpuStepOperation::MatteMix { base, graded, matte, .. } => {
                vec![*base, *graded, *matte]
            }
            TemporalGpuStepOperation::PreviewWindow { original, processed, .. } => {
                vec![*original, *processed]
            }
            TemporalGpuStepOperation::Auxiliary { input, auxiliary, .. } => {
                vec![*input, *auxiliary]
            }
        }
    }

    #[test]
    fn chroma_key_keeps_the_selection_feather_and_mask_in_each_temporal_context() {
        let mut effect = crate::instantiate_effect_node(EffectType::ChromaKey).unwrap();
        effect
            .set_static_value_by_parameter(
                &EffectType::ChromaKey.parameter_id("smoothing").unwrap(),
                PropertyValue::Enum("high".into()),
            )
            .unwrap();
        let program = PreparedEffectProgram::prepare(
            &[effect, authored_echo()],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let plan = frozen(
            &program,
            TimelineTime::new(1, 2).unwrap(),
            extent().full_frame_roi(),
        )
        .plan_gpu_execution()
        .unwrap();
        assert_eq!(plan.contexts().len(), 2);
        let mut masks = 0;
        for step in plan.steps() {
            let TemporalGpuStepOperation::Mask {
                input,
                mask,
                invert: true,
                mask_op: crate::MaskOp::Add,
            } = step.operation()
            else {
                continue;
            };
            let operation =
                |value| plan.steps().iter().find(|s| s.value() == value).unwrap().operation();
            let TemporalGpuStepOperation::MatteFeather { input: raw, .. } = operation(*mask) else {
                panic!("missing feather before mask")
            };
            assert!(matches!(operation(*raw),TemporalGpuStepOperation::KeyMatte{
                input:source,producer:crate::GpuMatteSelection::ChromaKeyWorkbook(_)
            } if source==input));
            masks += 1;
        }
        assert_eq!(masks, 2);
    }

    #[test]
    fn qualifier_keyer_retains_its_typed_consumer_in_each_temporal_context() {
        for preview in [false, true] {
            let mut effect = crate::instantiate_effect_node(EffectType::Qualifier).unwrap();
            for (name, value) in [
                ("matte_preview", PropertyValue::Bool(preview)),
                ("blur_radius", PropertyValue::Float(2000.)),
            ] {
                effect
                    .set_static_value_by_parameter(
                        &EffectType::Qualifier.parameter_id(name).unwrap(),
                        value,
                    )
                    .unwrap();
            }
            let program = PreparedEffectProgram::prepare(
                &[effect, authored_echo()],
                &[],
                WorkingColorSpace::LinearRec709,
            )
            .unwrap();
            let plan = frozen(
                &program,
                TimelineTime::new(1, 2).unwrap(),
                extent().full_frame_roi(),
            )
            .plan_gpu_execution()
            .unwrap();
            assert_eq!(plan.contexts().len(), 2);
            let mut branches = 0;
            for stage in plan.steps() {
                let TemporalGpuStepOperation::KeyMatte {
                    input: source,
                    producer: crate::GpuMatteSelection::QualifierKeyer(keyer),
                } = stage.operation()
                else {
                    continue;
                };
                assert_eq!(keyer.matte_preview(), preview);
                assert_eq!(keyer.gpu_pass_count(), 8);
                assert!(plan.steps().iter().any(|s| match s.operation() {
                    TemporalGpuStepOperation::Mask {
                        input,
                        mask,
                        invert: false,
                        mask_op: crate::MaskOp::Add,
                    } => !preview && input == source && *mask == stage.value(),
                    TemporalGpuStepOperation::MattePreview { input, invert: false } =>
                        preview && *input == stage.value(),
                    _ => false,
                }));
                branches += 1;
            }
            assert_eq!(branches, 2);
        }
    }

    #[test]
    fn echo_with_set_matte_lowers_to_one_ordered_device_schedule() {
        let program = echo_program(true);
        let now = TimelineTime::new(1, 2).unwrap();
        let plan = frozen(&program, now, extent().full_frame_roi()).plan_gpu_execution().unwrap();

        // Two evaluation contexts, each with its own raw source and its own
        // auxiliary raster on the same compiled slot.
        let leaves = plan.leaves();
        assert_eq!(leaves.len(), 4, "{leaves:?}");
        let source_times = leaves
            .iter()
            .filter_map(|leaf| match leaf.request() {
                TemporalGpuLeafRequest::Source(request) => Some(request.time()),
                TemporalGpuLeafRequest::Auxiliary(_) | TemporalGpuLeafRequest::Mask { .. } => None,
            })
            .collect::<Vec<_>>();
        let auxiliary = leaves
            .iter()
            .filter_map(|leaf| match leaf.request() {
                TemporalGpuLeafRequest::Source(_) | TemporalGpuLeafRequest::Mask { .. } => None,
                TemporalGpuLeafRequest::Auxiliary(demand) => {
                    Some((demand.context_time(), demand.slot()))
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(source_times.len(), 2, "{source_times:?}");
        assert!(source_times.contains(&now));
        assert_eq!(auxiliary.len(), 2, "{auxiliary:?}");
        assert!(auxiliary.contains(&(now, 0)));
        assert!(
            auxiliary.iter().all(|(time, slot)| *slot == 0 && *time <= now),
            "{auxiliary:?}"
        );

        // Each frozen context keeps the instant and the frame seed its passes
        // must record with; leaves belong to no context.
        let contexts = plan.contexts();
        assert_eq!(contexts.len(), 2, "{contexts:?}");
        assert_eq!(contexts[0].time(), now);
        assert!(contexts[1].time() <= now);
        // The root context keeps the request's output seed; a sampled context
        // keeps the seed its evaluator produced, exactly like the scalar
        // executor, so a noise pass records the same instant on either path.
        assert_eq!(contexts[0].frame_seed(), plan.request().output_frame_seed());
        assert_eq!(contexts[1].frame_seed(), 1);
        for step in plan.steps() {
            let TemporalGpuValue::Graph { context, .. } = step.value() else {
                panic!("a step must produce a graph value: {step:?}");
            };
            assert_eq!(
                plan.frame_seed(step.value()),
                Some(contexts[context].frame_seed())
            );
        }
        for leaf in leaves {
            assert_eq!(plan.frame_seed(leaf.value()), None, "{leaf:?}");
        }

        // Set Matte is a spatial pass with no host slot: the auxiliary raster is
        // a resident value inside the schedule.
        assert!(
            plan.steps().iter().any(|step| matches!(
                step.operation(),
                TemporalGpuStepOperation::Auxiliary {
                    pass: EffectGpuSpatialPass::SetMatte { external_slot: None, .. },
                    ..
                }
            )),
            "{:?}",
            plan.steps()
        );

        // Every pass reads only values that already exist, so a backend may
        // record them in array order.
        let mut available = leaves.iter().map(|leaf| leaf.value()).collect::<HashSet<_>>();
        for step in plan.steps() {
            for input in step_inputs(step.operation()) {
                assert!(
                    available.contains(&input),
                    "step {step:?} reads an earlier value"
                );
            }
            available.insert(step.value());
        }
        assert!(available.contains(&plan.root()));
        assert_eq!(plan.root(), plan.steps().last().unwrap().value());
    }

    #[test]
    fn echo_without_a_second_input_schedules_only_source_leaves() {
        let program = echo_program(false);
        let now = TimelineTime::new(1, 2).unwrap();
        let plan = frozen(&program, now, extent().full_frame_roi()).plan_gpu_execution().unwrap();
        assert!(!plan.leaves().is_empty());
        assert!(
            plan.leaves()
                .iter()
                .all(|leaf| matches!(leaf.request(), TemporalGpuLeafRequest::Source(_))),
            "{:?}",
            plan.leaves()
        );
        assert!(plan.steps().iter().any(|step| matches!(
            step.operation(),
            TemporalGpuStepOperation::TemporalBlend { .. }
        )));
    }

    #[test]
    fn device_schedule_refuses_a_partial_output_roi() {
        let program = echo_program(true);
        let now = TimelineTime::new(1, 2).unwrap();
        let execution = frozen(&program, now, EffectPixelRoi::new(0, 0, 2, 2));
        assert_eq!(
            execution.plan_gpu_execution().unwrap_err(),
            EffectTemporalGpuPlanBlocker::PartialRoi
        );
    }

    #[test]
    fn temporal_spatial_step_refuses_a_changed_raster() {
        let mut grow = crate::instantiate_effect_node(EffectType::GrowBounds).unwrap();
        grow.set_static_value_by_parameter(
            &EffectType::GrowBounds.parameter_id("pixels").unwrap(),
            PropertyValue::Float(2.0),
        )
        .unwrap();
        let program = PreparedEffectProgram::prepare(
            &[grow, authored_echo()],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let execution = frozen(
            &program,
            TimelineTime::new(1, 2).unwrap(),
            extent().full_frame_roi(),
        );
        let error = execution.plan_gpu_execution().unwrap_err();
        assert!(
            matches!(error, EffectTemporalGpuPlanBlocker::NodeNotAdmitted { ref reason, .. }
                if reason.contains("grow_bounds") && reason.contains("different raster")),
            "{error}",
        );
    }

    #[test]
    fn device_identity_follows_the_frozen_instant() {
        let program = echo_program(true);
        let now = TimelineTime::new(1, 2).unwrap();
        let later = TimelineTime::new(3, 4).unwrap();
        let first = frozen(&program, now, extent().full_frame_roi()).plan_gpu_execution().unwrap();
        let repeat = frozen(&program, now, extent().full_frame_roi()).plan_gpu_execution().unwrap();
        let other =
            frozen(&program, later, extent().full_frame_roi()).plan_gpu_execution().unwrap();
        assert_eq!(first.cache_identity(), repeat.cache_identity());
        assert_eq!(first.fingerprint(), repeat.fingerprint());
        assert_ne!(first.cache_identity(), other.cache_identity());
    }

    #[test]
    fn admitting_gpu_f32_does_not_open_a_single_frame_route() {
        // The contract widening above only makes the device schedule legal. A
        // single-frame executor must still refuse the cross-time edge by name,
        // so an echo layer can never be recorded by the point or spatial
        // compositor route.
        let program = echo_program(false);
        let now = TimelineTime::new(1, 2).unwrap();
        let execution = frozen(&program, now, extent().full_frame_roi());
        let graph = execution.graph();

        // No spatial pass claims the edge, so the spatial lowerer falls through
        // to the point lowerer and refuses it by name.
        assert!(
            crate::spatial_pass_for(&crate::EffectRenderOp::TemporalFrameBlend {
                sample_offset: TimelineTime::new(-1, 4).unwrap(),
                mix: 1.0,
            })
            .is_none()
        );

        let spatial = crate::lower_effect_graph_to_gpu_pipeline(graph)
            .expect_err("an echo graph has no single-frame spatial pipeline");
        assert!(
            spatial.to_string().contains("temporal_frame_blend")
                || spatial.to_string().contains("disconnected_chain"),
            "{spatial}"
        );
    }

    #[test]
    fn posterize_time_schedules_one_held_frame_on_the_device() {
        let mut effect = crate::instantiate_effect_node(EffectType::PosterizeTime).unwrap();
        effect
            .set_static_value_by_parameter(
                &EffectType::PosterizeTime.parameter_id("frame_rate").unwrap(),
                PropertyValue::Float(24.0),
            )
            .unwrap();
        let program =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .unwrap();
        let now = TimelineTime::new(51, 100).unwrap();
        let held = TimelineTime::new(1, 2).unwrap();
        let execution = frozen(&program, now, extent().full_frame_roi());
        let schedule = execution.plan_gpu_execution().unwrap();
        let mut times = schedule
            .leaves()
            .iter()
            .filter_map(|leaf| match leaf.request() {
                TemporalGpuLeafRequest::Source(request) => Some(request.time()),
                TemporalGpuLeafRequest::Auxiliary(_) | TemporalGpuLeafRequest::Mask { .. } => None,
            })
            .collect::<Vec<_>>();
        times.sort();
        let mut expected = vec![now, held];
        expected.sort();
        assert_eq!(
            times, expected,
            "the current and the held frame are the leaves"
        );
        assert_eq!(schedule.step_count(), 1, "one hold is one sampled frame");
        let step = schedule.steps().first().expect("the hold is a step");
        match step.operation() {
            TemporalGpuStepOperation::TemporalBlend { input, sample, mix } => {
                assert_eq!(*mix, 1.0, "the held frame replaces the current one");
                assert_ne!(input, sample, "the hold reads a different address");
            }
            other => panic!("posterize time must lower to a temporal blend, {other:?}"),
        }
        assert_eq!(schedule.root(), step.value());
        assert_eq!(
            schedule.contexts().len(),
            1,
            "a hold stays inside one instant graph"
        );
        assert_eq!(schedule.contexts()[0].time(), now);
        assert_eq!(
            schedule.frame_seed(step.value()),
            Some(schedule.request().output_frame_seed())
        );
    }
}
